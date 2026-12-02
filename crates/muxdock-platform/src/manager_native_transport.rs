//! Shared owned local Claude transport: held PTY, strict manifest binding and
//! bounded VT output. No Manager/Worker identity, input permit or stop contract
//! is manufactured here. Only terminal protocol replies are emitted directly.
use crate::manager_dispatcher::DispatchError;
use crate::manager_local_directory::{VerifiedLocalDirectory, same_claimed_directory_name};
use crate::manager_native_terminal::NativeTerminalOutput;
use crate::manager_receipts::read_receipt;
use crate::pty::{Pty, PtySize, SpawnConfig, spawn_pty};
use muxdock_core::manager_directory::LocalDirectoryObject;
use muxdock_core::vt::shared_screen::SharedScreen;
use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub type RawWriter = Arc<Mutex<Box<dyn Write + Send>>>;
pub type OwnedPty = Arc<Mutex<Box<dyn Pty>>>;

enum OutputOwner {
    Native(Box<VtParser<SharedScreen>>),
    Host(Arc<dyn NativeTerminalOutput>),
    Transferring,
}

pub struct TerminalState {
    pub screen: Arc<Mutex<ScreenBuffer>>,
    output: OutputOwner,
    pub output_bytes: u64,
    pub reader_error: Option<String>,
}

impl TerminalState {
    pub fn new(screen: ScreenBuffer) -> Self {
        let screen = Arc::new(Mutex::new(screen));
        let parser = VtParser::new(SharedScreen::new(Arc::clone(&screen)));
        Self {
            screen,
            output: OutputOwner::Native(Box::new(parser)),
            output_bytes: 0,
            reader_error: None,
        }
    }

    pub fn feed_output(&mut self, bytes: &[u8]) {
        match &mut self.output {
            OutputOwner::Native(parser) => parser.feed(bytes),
            OutputOwner::Host(output) => output.feed_output(bytes),
            OutputOwner::Transferring => {
                self.reader_error = Some("native terminal transfer incomplete".into());
                return;
            }
        }
        self.output_bytes = self.output_bytes.saturating_add(bytes.len() as u64);
    }

    pub fn mount<T: NativeTerminalOutput + 'static>(
        &mut self,
        factory: impl FnOnce(VtParser<SharedScreen>) -> Arc<T>,
    ) -> Result<Arc<T>, DispatchError> {
        if self.reader_error.is_some() || !matches!(self.output, OutputOwner::Native(_)) {
            return Err(DispatchError::Blocked(
                "native terminal unavailable or already mounted",
            ));
        }
        let OutputOwner::Native(parser) =
            std::mem::replace(&mut self.output, OutputOwner::Transferring)
        else {
            return Err(DispatchError::Blocked(
                "native terminal transfer unavailable",
            ));
        };
        let runtime = factory(*parser);
        self.output = OutputOwner::Host(runtime.clone());
        Ok(runtime)
    }

    pub fn resize(
        &self,
        size: ScreenSize,
        resize_pty: &mut dyn FnMut() -> io::Result<()>,
    ) -> io::Result<bool> {
        match &self.output {
            OutputOwner::Native(_) => {
                let mut screen = self
                    .screen
                    .lock()
                    .map_err(|_| io::Error::other("native screen poisoned"))?;
                resize_pty()?;
                let changed = screen.size() != size;
                if changed {
                    screen.resize(size);
                }
                drop(screen);
                Ok(changed)
            }
            OutputOwner::Host(output) => output.resize(size, resize_pty),
            OutputOwner::Transferring => {
                Err(io::Error::other("native terminal transfer incomplete"))
            }
        }
    }
}

#[derive(Clone)]
pub struct BindingGuard {
    pub pty: OwnedPty,
    pub manifest: PathBuf,
    pub pid: u32,
    pub session_id: String,
    pub directory: PathBuf,
    pub directory_object: LocalDirectoryObject,
    pub launched_ms: u64,
}

#[derive(Deserialize)]
struct ClaudeManifest {
    pid: u32,
    #[serde(rename = "sessionId")]
    session_id: String,
    cwd: String,
    #[serde(rename = "updatedAt")]
    updated_at_ms: u64,
}

impl BindingGuard {
    pub fn alive(&self) -> io::Result<bool> {
        let mut pty = self
            .pty
            .lock()
            .map_err(|_| io::Error::other("owned PTY lock poisoned"))?;
        pty.try_wait()
            .map(|exited| !exited)
            .map_err(io::Error::other)
    }

    pub fn verify(&self) -> io::Result<()> {
        if !self.alive()? {
            return Err(io::Error::other("owned native child exited"));
        }
        let bytes = read_receipt(&self.manifest)
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("native identity manifest has not appeared"))?;
        let manifest: ClaudeManifest = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if manifest.pid != self.pid
            || manifest.session_id != self.session_id
            || !Path::new(&manifest.cwd).is_absolute()
        {
            return Err(io::Error::other(
                "native manifest does not match owned launch/session/actual cwd",
            ));
        }
        let actual_directory = VerifiedLocalDirectory::capture(Path::new(&manifest.cwd))?;
        let reserved_name = self
            .directory
            .to_str()
            .ok_or_else(|| io::Error::other("reserved directory name is not UTF-8"))?;
        if !same_claimed_directory_name(
            reserved_name,
            &actual_directory.identity().canonical_at_claim,
        )? || actual_directory.identity().object != self.directory_object
        {
            return Err(io::Error::other(
                "native manifest directory does not match the reserved directory object",
            ));
        }
        if manifest.updated_at_ms < self.launched_ms {
            return Err(io::Error::other("native manifest predates this launch"));
        }
        // Check the owned child again after file I/O; never attach to a reused PID.
        if !self.alive()? {
            return Err(io::Error::other(
                "owned native child exited during observation",
            ));
        }
        Ok(())
    }
}

/// Lifetime owner. Dropping requests termination through only the held child
/// handle; it does not claim the child exited or that all activity stopped.
pub struct OwnedNativeTransport {
    pub guard: BindingGuard,
    pub raw: RawWriter,
    pub terminal: Arc<Mutex<TerminalState>>,
}
impl OwnedNativeTransport {
    pub fn spawn(
        command: &SpawnConfig,
        size: PtySize,
        config_dir: &Path,
        native_id: String,
        directory: &VerifiedLocalDirectory,
    ) -> Result<Self, DispatchError> {
        let launched_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let launched_ms = u64::try_from(launched_ms)
            .map_err(|_| DispatchError::Blocked("launch clock overflow"))?;
        // Detect prior changes immediately before path-based spawn, without
        // claiming an OS lease against uncooperative filesystem mutation.
        directory.revalidate().map_err(DispatchError::Encoding)?;
        let mut pty = spawn_pty(command, size)
            .map_err(|error| DispatchError::Encoding(io::Error::other(error)))?;
        let handles = (|| {
            let pid = pty
                .process_id()
                .ok_or_else(|| io::Error::other("owned child PID unavailable"))?;
            Ok::<_, io::Error>((
                pid,
                pty.try_writer().map_err(io::Error::other)?,
                pty.try_reader().map_err(io::Error::other)?,
            ))
        })();
        let (pid, writer, reader) = match handles {
            Ok(handles) => handles,
            Err(error) => {
                let _ = pty.kill();
                return Err(DispatchError::Encoding(error));
            }
        };
        let guard = BindingGuard {
            pty: Arc::new(Mutex::new(pty)),
            manifest: config_dir.join("sessions").join(format!("{pid}.json")),
            pid,
            session_id: native_id,
            directory: PathBuf::from(&directory.identity().canonical_at_claim),
            directory_object: directory.identity().object.clone(),
            launched_ms,
        };
        let raw = Arc::new(Mutex::new(writer));
        let terminal = match start_reader(Arc::clone(&raw), reader, size) {
            Ok(terminal) => terminal,
            Err(error) => {
                guard.kill_owned();
                return Err(DispatchError::Encoding(error));
            }
        };
        Ok(Self {
            guard,
            raw,
            terminal,
        })
    }
}
impl BindingGuard {
    fn kill_owned(&self) {
        if let Ok(mut pty) = self.pty.lock() {
            let _ = pty.kill();
        }
    }
}
impl Drop for OwnedNativeTransport {
    fn drop(&mut self) {
        self.guard.kill_owned();
    }
}
fn start_reader(
    raw: RawWriter,
    reader: Box<dyn Read + Send>,
    size: PtySize,
) -> io::Result<Arc<Mutex<TerminalState>>> {
    let mut screen = ScreenBuffer::new(ScreenSize {
        cols: size.cols,
        rows: size.rows,
    });
    screen.set_scrollback_capacity(256);
    screen.set_reply_writer(move |bytes| {
        if let Ok(mut writer) = raw.lock() {
            let _ = writer
                .write_all(bytes.as_bytes())
                .and_then(|()| writer.flush());
        }
    });
    let terminal = Arc::new(Mutex::new(TerminalState::new(screen)));
    let observed = Arc::clone(&terminal);
    std::thread::Builder::new()
        .name("manager-native-reader".into())
        .spawn(move || read_output(reader, &observed))?;
    Ok(terminal)
}

pub fn screen_text(screen: &ScreenBuffer) -> (String, bool) {
    const LIMIT: usize = 64 * 1024;
    let mut text = String::new();
    for row in 0..screen.size().rows {
        if row > 0 {
            text.push('\n');
        }
        text.push_str(screen.row_text(row).trim_end());
        if text.len() > LIMIT {
            let mut boundary = LIMIT;
            while !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            text.truncate(boundary);
            return (text, true);
        }
    }
    (text, false)
}

fn read_output(mut reader: Box<dyn Read + Send>, terminal: &Mutex<TerminalState>) {
    let mut bytes = [0_u8; 4096];
    loop {
        let read = reader.read(&mut bytes);
        let Ok(mut state) = terminal.lock() else {
            return;
        };
        match read {
            Ok(0) => {
                state.reader_error = Some("native reader reached EOF".into());
                return;
            }
            Ok(n) => {
                state.feed_output(&bytes[..n]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                state.reader_error = Some(error.to_string());
                return;
            }
        }
    }
}

pub fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

pub fn launch_path(canonical: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(path) = canonical.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        if let Some(unc) = path.strip_prefix(r"UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        return PathBuf::from(path);
    }
    canonical.to_path_buf()
}

#[cfg(test)]
#[path = "manager_native_terminal_tests.rs"]
mod terminal_tests;
