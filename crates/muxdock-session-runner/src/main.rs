use std::{io, path::PathBuf};

// musl's allocator keeps freed memory; the Host allocates through mimalloc on
// Linux so a long-running process returns it (ADR-0272).
#[global_allocator]
static ALLOCATOR: muxdock_platform::host_allocator::HostAllocator =
    muxdock_platform::host_allocator::HostAllocator;

fn main() {
    if let Err(error) = main_result() {
        eprintln!("muxdock-session-runner: {error}");
        std::process::exit(1);
    }
}

fn main_result() -> io::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut state_dir = None;
    let mut run_id = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--state-dir") => state_dir = args.next().map(PathBuf::from),
            Some("--run-id") => run_id = args.next().and_then(|value| value.into_string().ok()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected --state-dir PATH --run-id ID",
                ));
            }
        }
    }
    let directory = state_dir
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--state-dir required"))?;
    let id =
        run_id.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "--run-id required"))?;
    muxdock_session_runner::runtime::run(&directory, &id)
}
