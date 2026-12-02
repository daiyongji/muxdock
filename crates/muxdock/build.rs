//! Embed the gzipped helper binaries (one per supported target triple)
//! into the muxdock executable.
//!
//! Inputs (produced by `cargo xtask cross-build-helper && package-helpers`):
//!     target/helpers/<triple>/muxdock-helper.gz
//!
//! When a file is missing, the build emits an empty placeholder and a
//! `cargo:warning`. Stable release builds gate on `MUXDOCK_REQUIRE_HELPERS=1`,
//! which turns every warning into a hard error. An explicitly limited Windows
//! Preview may instead set `MUXDOCK_REQUIRE_LINUX_HELPERS=1`.

#![allow(clippy::expect_used)] // build-time panics are diagnostics

use std::env;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::read::GzDecoder;
use muxdock_helper_proto::{PROTOCOL_VERSION, find_stamped_protocol};
use sha2::{Digest as _, Sha256};

const TRIPLES: &[&str] = &[
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
];
const ICON_SIZES: &[u16] = &[16, 20, 24, 32, 40, 48, 64, 128, 256];
const ANGLE_X64_RUNTIME: &[(&str, &str)] = &[
    (
        "libEGL.dll",
        "cc89ac986688c3bcdec9799fc589d415950c5e0c4d1fc88124e672108c98ea70",
    ),
    (
        "libGLESv2.dll",
        "2399d8f1d1d3ce7c729a8ceb6bda5a1df6f7c5b722cde8f4e482667b5799cb1d",
    ),
];

fn main() {
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let workspace_root = workspace_root();
    let require_all = env_flag("MUXDOCK_REQUIRE_HELPERS", "DOYEN_REQUIRE_HELPERS");
    let require_linux = env::var_os("MUXDOCK_REQUIRE_LINUX_HELPERS").is_some();
    assert!(
        !(require_all && require_linux),
        "set only one helper requirement policy"
    );
    // These gate the packaged-helper checks below; rerun when they change.
    println!("cargo:rerun-if-env-changed=MUXDOCK_REQUIRE_HELPERS");
    println!("cargo:rerun-if-env-changed=DOYEN_REQUIRE_HELPERS");
    println!("cargo:rerun-if-env-changed=MUXDOCK_REQUIRE_LINUX_HELPERS");
    println!("cargo:rerun-if-env-changed=MUXDOCK_ALLOW_STALE_HELPER");
    println!("cargo:rerun-if-env-changed=DOYEN_ALLOW_STALE_HELPER");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        require_windows_angle_cfg();
        stage_windows_angle_runtime(&workspace_root, &out_dir);
        embed_windows_resources(&workspace_root, &out_dir);
    }

    emit_git_stamp(&workspace_root);

    // Watch the helpers root dir, NOT the per-triple files. Emitting
    // `rerun-if-changed` for a *missing* path makes Cargo treat this crate as
    // perpetually Dirty — it relinks the `muxdock` binary on every `cargo build`
    // even when nothing changed (verified: `cargo build -v` prints
    // "Dirty muxdock: the file `…muxdock-helper.gz` is missing"). In dev the
    // helpers are usually unpackaged, so those paths never exist. Watching the
    // (always-created) root dir instead detects packaging — its mtime bumps
    // when `cargo xtask package-helpers` adds a triple subdir — without the
    // missing-file churn.
    let helpers_root = workspace_root.join("target").join("helpers");
    let _ = fs::create_dir_all(&helpers_root);
    println!("cargo:rerun-if-changed={}", helpers_root.display());

    for triple in TRIPLES {
        let required = require_all || (require_linux && triple.contains("-linux-"));
        let src = helpers_root.join(triple).join("muxdock-helper.gz");
        let dst = out_dir.join(format!("muxdock-helper-{triple}.gz"));

        if src.is_file() {
            // Watch the real file so re-packaging with new bytes reruns us.
            println!("cargo:rerun-if-changed={}", src.display());
            let bytes = fs::read(&src).expect("read helper gz");
            write_if_changed(&dst, &bytes);
            verify_protocol(&bytes, triple, required);
        } else {
            assert!(
                !required,
                "required packaged helper {} is missing — run `cargo xtask cross-build-helper && cargo xtask package-helpers` first",
                src.display()
            );
            println!(
                "cargo:warning=helper for {triple} not packaged (looked at {}); using empty placeholder",
                src.display()
            );
            write_if_changed(&dst, b"");
        }
    }
    println!(
        "cargo:rustc-env=MUXDOCK_HELPERS_OUT_DIR={}",
        out_dir.display()
    );
}

/// Refuse a Windows binary that carries ANGLE DLLs but compiled wgpu-hal's
/// native WGL path. Cargo exposes custom target cfgs through `CARGO_CFG_*`.
fn require_windows_angle_cfg() {
    if env::var_os("CARGO_CFG_WINDOWS_ANGLE").is_none() {
        eprintln!(
            "Windows builds require --cfg windows_angle; use the checked-in .cargo/config.toml"
        );
        std::process::exit(1);
    }
}

/// Put the pinned ANGLE runtime beside the Windows executable for both
/// `cargo run` and packaged builds. `wgpu-hal` loads these names dynamically,
/// so a successful Rust link alone does not prove the application can start.
fn stage_windows_angle_runtime(workspace_root: &Path, out_dir: &Path) {
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH");
    assert_eq!(
        target_arch, "x86_64",
        "the Windows ANGLE runtime is currently packaged only for x86_64"
    );

    // OUT_DIR is `<profile>/build/muxdock-<hash>/out` in Cargo's original
    // layout and `<profile>/build/muxdock/<hash>/out` in the layout Cargo 1.100
    // uses; an explicit target triple inserts another directory above
    // `<profile>`. Either way the profile directory is the parent of the
    // nearest `build` ancestor (ADR-0232). A separate `build.build-dir` would
    // break this; MuxDock does not set one.
    let profile_dir = out_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .expect("muxdock OUT_DIR must be nested below a Cargo profile's build directory");
    let source_dir = workspace_root
        .join("packaging")
        .join("windows")
        .join("angle")
        .join("x64");

    for (name, expected_sha256) in ANGLE_X64_RUNTIME {
        let source = source_dir.join(name);
        println!("cargo:rerun-if-changed={}", source.display());
        let bytes = fs::read(&source).unwrap_or_else(|error| {
            eprintln!("read pinned ANGLE runtime {}: {error}", source.display());
            std::process::exit(1);
        });
        let actual_sha256 = sha256_hex(&bytes);
        assert_eq!(
            actual_sha256,
            *expected_sha256,
            "pinned ANGLE runtime hash mismatch for {}",
            source.display()
        );
        write_if_changed(&profile_dir.join(name), &bytes);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        encoded.push(char::from(HEX[usize::from(byte >> 4)]));
        encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    encoded
}

/// Capture the short commit hash (plus a `-dirty` marker when the working
/// tree has uncommitted changes) into `MUXDOCK_GIT_HASH` so the status bar can
/// show which build is running. Reruns whenever HEAD moves or the index
/// changes. Falls back to `unknown` when git isn't available (e.g. a source
/// tarball build) — the status bar then shows just the version.
/// The git directory behind `dot_git`: the directory itself in a normal
/// checkout, or the `gitdir:` target of a linked worktree's `.git` file.
fn resolve_git_dir(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(dot_git.to_path_buf());
    }
    let pointer = fs::read_to_string(dot_git).ok()?;
    let target = PathBuf::from(pointer.trim().strip_prefix("gitdir: ")?);
    let git_dir = if target.is_absolute() {
        target
    } else {
        dot_git.parent()?.join(target)
    };
    git_dir.is_dir().then_some(git_dir)
}

fn emit_git_stamp(workspace_root: &Path) {
    // Rerun when the checked-out commit changes. `HEAD` covers branch
    // switches; the resolved ref file covers new commits on the same branch.
    // In a linked worktree `.git` is a file naming the worktree's own git dir,
    // and branch refs live in the shared common dir; without following both,
    // a worktree build kept the stamp of an older commit.
    if let Some(git_dir) = resolve_git_dir(&workspace_root.join(".git")) {
        println!("cargo:rerun-if-changed={}", git_dir.join("HEAD").display());
        if let Ok(head) = fs::read_to_string(git_dir.join("HEAD"))
            && let Some(reference) = head.trim().strip_prefix("ref: ")
        {
            let common_dir = fs::read_to_string(git_dir.join("commondir"))
                .map_or_else(|_| git_dir.clone(), |common| git_dir.join(common.trim()));
            println!(
                "cargo:rerun-if-changed={}",
                common_dir.join(reference).display()
            );
        }
    }

    let hash = Command::new("git")
        .args(["-C"])
        .arg(workspace_root)
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let stamp = hash.map_or_else(
        || "unknown".to_string(),
        |h| {
            let dirty = Command::new("git")
                .args(["-C"])
                .arg(workspace_root)
                .args(["status", "--porcelain"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .is_some_and(|o| !o.stdout.is_empty());
            if dirty { format!("{h}-dirty") } else { h }
        },
    );
    println!("cargo:rustc-env=MUXDOCK_GIT_HASH={stamp}");
}

fn embed_windows_resources(workspace_root: &Path, out_dir: &Path) {
    let svg_path = workspace_root.join("assets").join("app-icon.svg");
    let manifest_path = workspace_root
        .join("packaging")
        .join("windows")
        .join("muxdock.manifest");
    println!("cargo:rerun-if-changed={}", svg_path.display());
    println!("cargo:rerun-if-changed={}", manifest_path.display());

    let svg = fs::read(&svg_path).expect("read app icon SVG");
    let tree = resvg::usvg::Tree::from_data(&svg, &resvg::usvg::Options::default())
        .expect("parse app icon SVG");
    let frames = ICON_SIZES
        .iter()
        .map(|&size| render_icon_png(&tree, size))
        .collect::<Vec<_>>();
    let ico_path = out_dir.join("muxdock.ico");
    write_if_changed(&ico_path, &encode_ico(&frames));

    let rc_path = out_dir.join("muxdock-icon.rc");
    let res_path = out_dir.join("muxdock-icon.res");
    let ico_literal = ico_path.display().to_string().replace('\\', "\\\\");
    let manifest_literal = manifest_path.display().to_string().replace('\\', "\\\\");
    write_if_changed(
        &rc_path,
        format!("1 ICON \"{ico_literal}\"\r\n1 24 \"{manifest_literal}\"\r\n").as_bytes(),
    );

    let compiler = find_resource_compiler().unwrap_or_else(|| PathBuf::from("rc.exe"));
    let status = Command::new(&compiler)
        .arg("/nologo")
        .arg("/r")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("launch Windows resource compiler");
    assert!(
        status.success(),
        "Windows resource compiler {} failed with {status}",
        compiler.display()
    );

    println!("cargo:rustc-link-arg-bin=muxdock={}", res_path.display());
    // Pin the PE loader contract to Windows 10+. The application manifest
    // supplies the matching supportedOS identity; the WiX package applies the
    // narrower supported release floor of Windows 10 21H2 (build 19044).
    println!("cargo:rustc-link-arg-bin=muxdock=/SUBSYSTEM:WINDOWS,10.0");
}

fn render_icon_png(tree: &resvg::usvg::Tree, size: u16) -> (u16, Vec<u8>) {
    let pixel_size = u32::from(size);
    let mut pixmap =
        resvg::tiny_skia::Pixmap::new(pixel_size, pixel_size).expect("allocate app icon pixmap");
    let tree_size = tree.size();
    let transform = resvg::tiny_skia::Transform::from_scale(
        f32::from(size) / tree_size.width(),
        f32::from(size) / tree_size.height(),
    );
    resvg::render(tree, transform, &mut pixmap.as_mut());
    let png = pixmap.encode_png().expect("encode app icon PNG");
    (size, png)
}

fn encode_ico(frames: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let entry_bytes = u32::try_from(frames.len() * 16).expect("ICO entry bytes fit u32");
    let mut offset = 6 + entry_bytes;
    let mut ico = Vec::new();
    push_u16(&mut ico, 0);
    push_u16(&mut ico, 1);
    push_u16(
        &mut ico,
        u16::try_from(frames.len()).expect("ICO frame count fits u16"),
    );

    for (size, png) in frames {
        let dimension = u8::try_from(*size).unwrap_or(0);
        ico.extend_from_slice(&[dimension, dimension, 0, 0]);
        push_u16(&mut ico, 1);
        push_u16(&mut ico, 32);
        push_u32(
            &mut ico,
            u32::try_from(png.len()).expect("ICO PNG length fits u32"),
        );
        push_u32(&mut ico, offset);
        offset += u32::try_from(png.len()).expect("ICO PNG length fits u32");
    }

    for (_, png) in frames {
        ico.extend_from_slice(png);
    }
    ico
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn find_resource_compiler() -> Option<PathBuf> {
    if let Some(rc) = env::var_os("RC") {
        return Some(PathBuf::from(rc));
    }

    let sdk_bin = PathBuf::from(
        env::var_os("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".into()),
    )
    .join("Windows Kits")
    .join("10")
    .join("bin");
    let host_dir = match env::var("HOST").as_deref() {
        Ok(host) if host.starts_with("aarch64") => "arm64",
        Ok(host) if host.starts_with("i686") => "x86",
        _ => "x64",
    };

    let direct = sdk_bin.join(host_dir).join("rc.exe");
    if direct.is_file() {
        return Some(direct);
    }

    let mut version_dirs = fs::read_dir(&sdk_bin)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    version_dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    version_dirs
        .into_iter()
        .map(|dir| dir.join(host_dir).join("rc.exe"))
        .find(|path| path.is_file())
}

/// Decompress the packaged helper and check the protocol-version stamp it
/// embeds matches the `PROTOCOL_VERSION` this build speaks.
///
/// A *mismatch* (stamped, but the wrong version) is a hard error **always**,
/// not just under `MUXDOCK_REQUIRE_HELPERS`: such a helper gets installed on the
/// remote and then *rejected* at the version handshake, silently breaking all
/// SSH dock features — exactly the failure that shipped once (a v4 client
/// packaged a v3 helper, so remote `/context` read 200k instead of 1M). A
/// missing stamp stays a warning (best-effort defense, see below). Escape
/// hatch for the transitional "bumped the protocol, will repackage shortly"
/// case: set `MUXDOCK_ALLOW_STALE_HELPER=1` (ignored for every helper required
/// by the active policy, so release builds cannot ship a stale required helper).
fn verify_protocol(gz: &[u8], triple: &str, required: bool) {
    let mut decoder = GzDecoder::new(gz);
    let mut bytes = Vec::new();
    decoder
        .read_to_end(&mut bytes)
        .expect("decompress helper gz");

    match find_stamped_protocol(&bytes) {
        Some(v) if v == PROTOCOL_VERSION => {}
        Some(v) => {
            let msg = format!(
                "helper for {triple} embeds protocol v{v} but this build speaks v{PROTOCOL_VERSION} \
                 — a v{PROTOCOL_VERSION} client cannot handshake it (SSH dock stats silently break). \
                 Repackage with `cargo xtask package`, or set MUXDOCK_ALLOW_STALE_HELPER=1 to build anyway"
            );
            // A stamped-but-wrong helper is never valid to ship or run, so —
            // unlike a missing one (dev convenience: SSH just unavailable) —
            // hard-fail by default. The escape hatch never applies in release.
            let allow_stale =
                !required && env_flag("MUXDOCK_ALLOW_STALE_HELPER", "DOYEN_ALLOW_STALE_HELPER");
            assert!(allow_stale, "{msg}");
            println!("cargo:warning={msg}");
        }
        None => {
            // No stamp: either a helper built before stamping existed, or
            // a corrupt binary. Warn so it's visible, but don't block —
            // the stamp is best-effort defense, not a wire requirement.
            let msg = format!(
                "helper for {triple} has no protocol stamp; cannot verify it speaks v{PROTOCOL_VERSION} \
                 — consider repackaging with `cargo xtask cross-build-helper && cargo xtask package-helpers`"
            );
            assert!(!required, "{msg}");
            println!("cargo:warning={msg}");
        }
    }
}

fn env_flag(name: &str, legacy_name: &str) -> bool {
    env::var_os(name).is_some() || env::var_os(legacy_name).is_some()
}

/// Write `bytes` to `dst` only if the existing file differs (or is absent).
///
/// `include_bytes!` consumers re-trigger a full crate rebuild whenever the
/// referenced file's mtime changes. This build script reruns when the helpers
/// root dir changes (e.g. `cargo xtask package-helpers` adds a triple), so an
/// unconditional write would bump the embedded files' mtimes on every such
/// rerun and force a relink of the `muxdock` binary even when the bytes are
/// unchanged. Skipping the write when content is identical keeps mtimes (and
/// incremental builds) stable.
fn write_if_changed(dst: &std::path::Path, bytes: &[u8]) {
    if fs::read(dst).is_ok_and(|existing| existing == bytes) {
        return;
    }
    fs::write(dst, bytes).expect("write build artifact");
}

fn workspace_root() -> PathBuf {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(std::path::Path::parent)
        .map(std::path::Path::to_path_buf)
        .unwrap_or(manifest)
}
