//! Bounded nonblocking reads; an inherited pipe cannot keep collection waiting forever.
use super::output::{Observation, Parser};
use std::io::{self, Read};
use std::process::{ChildStderr, ChildStdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub(super) enum Pipe {
    Out(ChildStdout),
    Err(ChildStderr),
}
impl Pipe {
    fn prepare(&self) -> io::Result<()> {
        match self {
            Self::Out(pipe) => prepare(pipe),
            Self::Err(pipe) => prepare(pipe),
        }
    }
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Out(pipe) => available(pipe, bytes),
            Self::Err(pipe) => available(pipe, bytes),
        }
    }
}
#[cfg(windows)]
#[allow(clippy::unnecessary_wraps)] // Unix config is fallible; the Windows pipe is already nonblocking for PeekNamedPipe.
fn prepare<T: std::os::windows::io::AsRawHandle>(_: &T) -> io::Result<()> {
    Ok(())
}
#[cfg(unix)]
fn prepare<T: std::os::fd::AsFd>(pipe: &T) -> io::Result<()> {
    let flags = rustix::fs::fcntl_getfl(pipe)?;
    rustix::fs::fcntl_setfl(pipe, flags | rustix::fs::OFlags::NONBLOCK)?;
    Ok(())
}
#[cfg(windows)]
fn available<T: Read + std::os::windows::io::AsRawHandle>(
    pipe: &mut T,
    bytes: &mut [u8],
) -> io::Result<usize> {
    use windows::Win32::{Foundation::HANDLE, System::Pipes::PeekNamedPipe};
    let mut count = 0;
    #[allow(unsafe_code)]
    // Held child pipe; inspect available bytes without blocking on descendants.
    let result = unsafe {
        PeekNamedPipe(
            HANDLE(pipe.as_raw_handle()),
            None,
            0,
            None,
            Some(&raw mut count),
            None,
        )
    };
    if let Err(error) = result {
        if error.code().0.cast_unsigned() & 0xffff == 109 {
            return Ok(0);
        }
        return Err(io::Error::other(error));
    }
    if count == 0 {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    let count = (count as usize).min(bytes.len());
    pipe.read(&mut bytes[..count])
}
#[cfg(unix)]
fn available<T: Read>(pipe: &mut T, bytes: &mut [u8]) -> io::Result<usize> {
    pipe.read(bytes)
}

#[allow(clippy::needless_pass_by_value)] // The spawned pipe worker owns its stop flag and event sender.
pub(super) fn pump(
    mut pipe: Pipe,
    mut log: std::fs::File,
    stop: Arc<AtomicBool>,
    sender: mpsc::Sender<Observation>,
    mut parser: Option<Parser>,
    output: Option<super::CommandOutputSink>,
) {
    use std::io::Write as _;
    if let Err(error) = pipe.prepare() {
        let _ = sender.send(Observation::Error(format!(
            "native pipe unavailable: {error}"
        )));
        return;
    }
    let mut buffer = [0; 8192];
    let mut line = Vec::new();
    let mut discard = false;
    let mut logged = 0;
    let mut stop_at = None;
    loop {
        if stop.load(Ordering::Acquire) && stop_at.is_none() {
            stop_at = Some(Instant::now());
        }
        if stop_at.is_some_and(|time| time.elapsed() > Duration::from_secs(1)) {
            break;
        }
        let count = match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Err(error) => {
                let _ = sender.send(Observation::Error(format!(
                    "native pipe read failed: {error}"
                )));
                break;
            }
        };
        if let Some(output) = &output {
            output(&buffer[..count]);
        }
        if logged < 4 * 1024 * 1024 {
            let count = count.min(4 * 1024 * 1024 - logged);
            if log.write_all(&buffer[..count]).is_err() {
                let _ = sender.send(Observation::Error("native log write failed".into()));
            }
            logged += count;
        }
        for byte in &buffer[..count] {
            if *byte == b'\n' {
                if !discard {
                    if parser.is_none()
                        && line
                            .windows(b"apply deny-read ACLs".len())
                            .any(|window| window == b"apply deny-read ACLs")
                    {
                        let _ = sender.send(Observation::Error(
                            "native tool sandbox rejected a command (apply deny-read ACLs)".into(),
                        ));
                        stop.store(true, Ordering::Release);
                    }
                    if let Some(parser) = &mut parser {
                        for event in parser.line(&line) {
                            if sender.send(event).is_err() {
                                return;
                            }
                        }
                    }
                }
                line.clear();
                discard = false;
            } else if line.len() < 1024 * 1024 && !discard {
                line.push(*byte);
            } else {
                line.clear();
                discard = true;
            }
        }
    }
    if !line.is_empty()
        && !discard
        && let Some(parser) = &mut parser
    {
        for event in parser.line(&line) {
            let _ = sender.send(event);
        }
    }
    let _ = log.flush();
}
