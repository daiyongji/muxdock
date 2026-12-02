#![allow(clippy::unwrap_used)]

use std::fs;
use std::process::Command;

use muxdock_platform::remote::client::RemoteClient;

fn helper_command() -> Command {
    // The helper is at target/<profile>/muxdock-helper<EXE_SUFFIX>. Tests run
    // from target/<profile>/deps/ in Cargo's original layout and from
    // target/<profile>/build/<pkg>/<hash>/out/ in the layout Cargo 1.100 uses,
    // so look in each ancestor of the test executable.
    let exe = std::env::current_exe().unwrap();
    let name = format!("muxdock-helper{}", std::env::consts::EXE_SUFFIX);
    let path = exe
        .ancestors()
        .skip(1)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file());
    assert!(
        path.is_some(),
        "helper binary not found above {} — run `cargo build -p muxdock-helper` first",
        exe.display()
    );
    Command::new(path.unwrap())
}

#[test]
fn handshake_returns_helper_version() {
    let mut client = RemoteClient::from_command(helper_command()).unwrap();
    let version = client.handshake("test").unwrap();
    assert!(!version.is_empty());
    client.shutdown().unwrap();
}

#[test]
fn opencode_sessions_returns_empty_list() {
    let mut client = RemoteClient::from_command(helper_command()).unwrap();
    client.handshake("test").unwrap();
    let v = client.list_opencode_sessions().unwrap();
    assert!(v.is_empty());
    client.shutdown().unwrap();
}

#[test]
fn upload_then_download_round_trips_a_file_through_client_api() {
    let tmp = std::env::temp_dir().join("muxdock_client_upload_download");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let src = tmp.join("a.bin");
    let payload: Vec<u8> = (0..7777u32).flat_map(u32::to_be_bytes).collect();
    fs::write(&src, &payload).unwrap();
    let target = tmp.join("dst.bin");
    let copy_back = tmp.join("copy.bin");

    let mut client = RemoteClient::from_command(helper_command()).unwrap();
    client.handshake("test").unwrap();
    let mut accepted_bytes = 0;
    client
        .upload_with_progress(&src, target.to_str().unwrap(), |chunk| {
            accepted_bytes += chunk;
        })
        .unwrap();
    assert_eq!(accepted_bytes, payload.len() as u64);
    assert_eq!(fs::read(&target).unwrap(), payload);

    client
        .download(target.to_str().unwrap(), &copy_back)
        .unwrap();
    assert_eq!(fs::read(&copy_back).unwrap(), payload);

    client.shutdown().unwrap();
    let _ = fs::remove_dir_all(&tmp);
}
