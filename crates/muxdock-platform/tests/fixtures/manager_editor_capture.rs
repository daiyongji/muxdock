//! Standalone opt-in test helper, compiled only into the fixture's temporary
//! directory. Never installed as a production editor or Manager evidence port.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn main() -> io::Result<()> {
    let root = PathBuf::from(
        std::env::var_os("MUXDOCK_EDITOR_CAPTURE")
            .ok_or_else(|| io::Error::other("missing fixture destination"))?,
    );
    // Reserve each invocation separately. A missing second file can no longer
    // mean that the first capture was overwritten, removed or still publishing.
    let directory = (1..=3)
        .find_map(|sequence| {
            let path = root.join(format!("{sequence:08}"));
            match fs::create_dir(&path) {
                Ok(()) => Some(Ok(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .ok_or_else(|| io::Error::other("fixture invocation limit exceeded"))??;
    let result = capture(&directory);
    if let Err(error) = &result {
        let detail: String = error.to_string().chars().take(1024).collect();
        publish(&directory.join("failure.txt"), detail.as_bytes())?;
    }
    result
}

fn capture(directory: &Path) -> io::Result<()> {
    // Record invocation before parsing argv or opening the source so a called
    // editor that fails cannot be confused with a missing editor invocation.
    let args: Vec<_> = std::env::args_os().skip(1).take(3).collect();
    let argv = format!("{args:?}");
    if argv.len() > 16_384 {
        return Err(io::Error::other("native editor argv exceeds 16 KiB"));
    }
    publish(&directory.join("argv.txt"), argv.as_bytes())?;
    if args.len() != 1 {
        return Err(io::Error::other("unexpected native editor arguments"));
    }
    let source = &args[0];
    let file = File::open(source)
        .map_err(|error| io::Error::other(format!("source open failed: {error}")))?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("native export is not a file"));
    }
    let mut bytes = Vec::new();
    file.take(65_537).read_to_end(&mut bytes)?;
    if bytes.len() > 65_536 {
        return Err(io::Error::other("native export exceeds 64 KiB"));
    }
    publish(&directory.join("capture.txt"), &bytes)?;
    publish(
        &directory.join("pid.txt"),
        std::process::id().to_string().as_bytes(),
    )?;
    // Let the fixture open and verify a process handle before this helper exits.
    // This is a bounded file handshake, not a terminal delay or editor permit.
    let until = Instant::now() + Duration::from_secs(8);
    while !directory.join("release").try_exists()? {
        if Instant::now() >= until {
            return Err(io::Error::other("fixture did not release capture helper"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut after = Vec::new();
    File::open(source)?.take(65_537).read_to_end(&mut after)?;
    if after != bytes {
        return Err(io::Error::other(
            "native source changed while helper was open",
        ));
    }
    publish(&directory.join("source-unchanged.txt"), b"true")?;
    Ok(())
}

fn publish(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = destination.with_extension("tmp");
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    output.write_all(bytes)?;
    output.sync_all()?;
    drop(output);
    fs::rename(temporary, destination)
}
