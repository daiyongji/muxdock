//! cargo xtask — workspace helper tasks.
//!
//! Subcommands:
//! - `package` — `cross-build-helper` then `package-helpers` in one step. Use
//!   this when a protocol bump (or helper logic change) needs fresh embedded
//!   binaries; additive `params`/`extra` dock-stat changes do NOT need it
//!   (see ADR-0013).
//! - `cross-build-helper` — build all four helper targets via `cross`.
//! - `package-helpers` — gzip the built binaries for build.rs.
//! - `package-helper <triple>` — gzip one runner-local helper so a Windows
//!   and macOS build matrix can contribute artifacts independently.
//! - `release-build` — fail-closed preflight, then build an updater-enabled
//!   desktop binary or an update-disabled Windows installer, Portable binary,
//!   or Microsoft Store-managed binary. Native platform signing is optional.
//! - `store-msix-version` — map the workspace `SemVer` to the Store's required
//!   four-part package version.
//! - `render-store-assets <directory>` — rasterize the canonical SVG into the
//!   three unqualified PNG assets referenced by the Store manifest.
//! - `bump-patch` — transactionally increment the workspace patch version,
//!   mirror it into Packager.toml, and refresh Cargo.lock.
//! - `verify-windows-msi` — decompile a final MSI and verify its Windows 10
//!   21H2 launch condition plus the packaged executable's PE contract.
//! - `verify-windows-runtime <directory>` — verify a loose x64 Windows
//!   executable plus its pinned ANGLE runtime (also used after MSIX unpack).
//! - `package-web` — build the browser Live Remote core for release, run the
//!   matching wasm-bindgen CLI, and assemble static files under
//!   `target/web-joiner/`.
//! - `update-manifest` — combine signed updater artifacts into the static
//!   channel manifest that is promoted only after smoke acceptance.
//! - `helper-cli upload|download <local> <remote>` — drive a *local* helper
//!   subprocess for manual verification (Task 7.1).
//! - `third-party-notices` — regenerate the Rust crate license notices that
//!   the desktop packages ship (needs cargo-about; see ADR-0231).

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use sha2::{Digest as _, Sha256};

mod notices;
mod ui_test_mcp;

const TARGETS: &[(&str, &str)] = &[
    ("x86_64-unknown-linux-musl", "muxdock-helper"),
    ("aarch64-unknown-linux-musl", "muxdock-helper"),
    ("x86_64-apple-darwin", "muxdock-helper"),
    ("aarch64-apple-darwin", "muxdock-helper"),
];

const WINDOWS_10_SUPPORTED_OS_ID: &str = "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}";
const WINDOWS_APP_ID: &str = "com.muxdock.app";
const WINDOWS_MIN_BUILD: u32 = 19_044;
const WINDOWS_BUILD_PROPERTY: &str = "MUXDOCK_WINDOWS_BUILD";
const WINDOWS_BUILD_SEARCH_ID: &str = "MuxDockWindowsBuild";
const PE_MACHINE_AMD64: u16 = 0x8664;
const PE_MACHINE_ARM64: u16 = 0xAA64;
const PE_MAGIC_64: u16 = 0x020B;
const PE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
const DYNAMIC_MSVC_RUNTIME_DLLS: &[&[u8]] = &[
    b"vcruntime140.dll",
    b"vcruntime140_1.dll",
    b"msvcp140.dll",
    b"ucrtbase.dll",
];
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
const STORE_DISTRIBUTION_ENV: &str = "MUXDOCK_DISTRIBUTION";
const STORE_DISTRIBUTION_VALUE: &str = "microsoft-store";
const STORE_BUILD_RECEIPT: &str = "muxdock.store-build.json";
const STORE_ASSETS: &[(&str, u16)] = &[
    ("StoreLogo.png", 50),
    ("Square150x150Logo.png", 150),
    ("Square44x44Logo.png", 44),
];

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        return usage();
    };
    match cmd.as_str() {
        "package" => exit(package()),
        "cross-build-helper" => exit(cross_build_helper()),
        "package-helpers" => exit(package_helpers()),
        "package-helper" => {
            let package_args = args.collect::<Vec<_>>();
            exit(package_helper(&package_args))
        }
        "package-web" => exit(package_web()),
        "bump-patch" => {
            let bump_args = args.collect::<Vec<_>>();
            exit(bump_patch(&bump_args))
        }
        "release-build" => {
            let release_args = args.collect::<Vec<_>>();
            exit(release_build(&release_args))
        }
        "store-msix-version" => {
            let version_args = args.collect::<Vec<_>>();
            exit(store_msix_version(&version_args))
        }
        "render-store-assets" => {
            let render_args = args.collect::<Vec<_>>();
            exit(render_store_assets(&render_args))
        }
        "verify-windows-runtime" => {
            let verify_args = args.collect::<Vec<_>>();
            exit(verify_windows_runtime(&verify_args))
        }
        "verify-windows-msi" => {
            let verify_args = args.collect::<Vec<_>>();
            exit(verify_windows_msi(&verify_args))
        }
        "update-manifest" => {
            let manifest_args = args.collect::<Vec<_>>();
            exit(update_manifest(&manifest_args))
        }
        "helper-cli" => helper_cli(args.collect()),
        "third-party-notices" => exit(notices::generate(&workspace_root())),
        "ui-test-mcp" => ui_test_mcp::run(&workspace_root()),
        _ => usage(),
    }
}

/// Convert a worker's success flag into a process exit code.
fn exit(ok: bool) -> ExitCode {
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: cargo xtask <command>");
    eprintln!(
        "commands: package, cross-build-helper, package-helper, package-helpers, package-web, bump-patch, release-build, store-msix-version, render-store-assets, verify-windows-runtime, verify-windows-msi, update-manifest, helper-cli, third-party-notices, ui-test-mcp"
    );
    ExitCode::from(2)
}

/// Cross-build all helper targets and gzip them for `build.rs` in one step —
/// the painless path for a protocol bump. Stops at the first failure.
fn package() -> bool {
    cross_build_helper() && package_helpers()
}

fn cross_build_helper() -> bool {
    for (triple, bin) in TARGETS {
        eprintln!("[xtask] cross build --release -p muxdock-helper --target {triple}");
        let status = Command::new("cross")
            .args([
                "build",
                "--release",
                "-p",
                "muxdock-helper",
                "--target",
                triple,
                "--bin",
                bin,
            ])
            .status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => {
                eprintln!("[xtask] cross failed for {triple}: exit {:?}", s.code());
                return false;
            }
            Err(e) => {
                eprintln!(
                    "[xtask] cannot run cross ({e}). Install via `cargo install cross --git https://github.com/cross-rs/cross`"
                );
                return false;
            }
        }
    }
    true
}

fn package_helpers() -> bool {
    for (triple, bin) in TARGETS {
        if !package_helper_target(triple, bin) {
            return false;
        }
    }
    true
}

fn package_helper(args: &[String]) -> bool {
    let [triple] = args else {
        eprintln!("usage: cargo xtask package-helper <target-triple>");
        return false;
    };
    let Some((triple, bin)) = TARGETS.iter().find(|(candidate, _)| candidate == triple) else {
        eprintln!("[xtask] unsupported helper target: {triple}");
        return false;
    };
    package_helper_target(triple, bin)
}

fn package_helper_target(triple: &str, bin: &str) -> bool {
    use std::fs::{self, File};
    use std::io::Write;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use muxdock_helper_proto::{PROTOCOL_VERSION, find_stamped_protocol};

    let workspace_root = workspace_root();
    let target_root = workspace_root.join("target");
    let helpers_dir = target_root.join("helpers");

    let src = target_root
        .join(triple)
        .join("release")
        .join(bin_with_ext(bin));
    let out_dir = helpers_dir.join(triple);
    let out = out_dir.join("muxdock-helper.gz");

    if !src.is_file() {
        eprintln!("[xtask] missing {triple}: no binary at {}", src.display());
        return false;
    }
    let binary = match fs::read(&src) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("[xtask] read {}: {e}", src.display());
            return false;
        }
    };
    match find_stamped_protocol(&binary) {
        Some(version) if version == PROTOCOL_VERSION => {}
        Some(version) => {
            eprintln!("[xtask] {triple} helper protocol v{version} != client v{PROTOCOL_VERSION}");
            return false;
        }
        None => {
            eprintln!("[xtask] {triple} helper has no protocol stamp");
            return false;
        }
    }
    if let Err(e) = fs::create_dir_all(&out_dir) {
        eprintln!("[xtask] cannot create {}: {e}", out_dir.display());
        return false;
    }

    let f = match File::create(&out) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[xtask] create {}: {e}", out.display());
            return false;
        }
    };
    let mut enc = GzEncoder::new(f, Compression::best());
    if let Err(e) = enc.write_all(&binary) {
        eprintln!("[xtask] gz write: {e}");
        return false;
    }
    if let Err(e) = enc.finish() {
        eprintln!("[xtask] gz finish {}: {e}", out.display());
        return false;
    }
    eprintln!("[xtask] packaged {}", out.display());
    true
}

/// Assemble the static browser Live Remote Preview without checking generated
/// wasm-bindgen files into source control.
fn package_web() -> bool {
    use std::fs;

    let workspace_root = workspace_root();
    eprintln!("[xtask] building release browser core");
    let cargo_status = Command::new("cargo")
        .current_dir(&workspace_root)
        .args([
            "build",
            "--release",
            "-p",
            "muxdock-web-core",
            "--lib",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .status();
    if !matches!(cargo_status, Ok(status) if status.success()) {
        eprintln!("[xtask] release WASM build failed");
        return false;
    }

    let output = workspace_root.join("target").join("web-joiner");
    let package_output = output.join("pkg");
    if output.exists()
        && let Err(error) = fs::remove_dir_all(&output)
    {
        eprintln!(
            "[xtask] cannot clear previous browser Preview {}: {error}",
            output.display()
        );
        return false;
    }
    if let Err(error) = fs::create_dir_all(&package_output) {
        eprintln!(
            "[xtask] cannot create {}: {error}",
            package_output.display()
        );
        return false;
    }
    let wasm_input = workspace_root
        .join("target")
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("muxdock_web_core.wasm");
    let bindgen_status = Command::new("wasm-bindgen")
        .current_dir(&workspace_root)
        .arg(&wasm_input)
        .args(["--target", "web", "--no-typescript", "--out-dir"])
        .arg(&package_output)
        .status();
    if !matches!(bindgen_status, Ok(status) if status.success()) {
        eprintln!(
            "[xtask] wasm-bindgen failed; install the Cargo.lock-matched CLI before packaging"
        );
        return false;
    }

    let source = workspace_root
        .join("crates")
        .join("muxdock-web-core")
        .join("web");
    for name in ["index.html", "app.js", "style.css", "security-headers.conf"] {
        let from = source.join(name);
        let to = output.join(name);
        if let Err(error) = fs::copy(&from, &to) {
            eprintln!(
                "[xtask] cannot copy {} to {}: {error}",
                from.display(),
                to.display()
            );
            return false;
        }
    }

    let expected = [
        output.join("index.html"),
        output.join("app.js"),
        output.join("style.css"),
        output.join("security-headers.conf"),
        package_output.join("muxdock_web_core.js"),
        package_output.join("muxdock_web_core_bg.wasm"),
    ];
    if let Some(missing) = expected.iter().find(|path| !path.is_file()) {
        eprintln!(
            "[xtask] packaged web artifact is missing {}",
            missing.display()
        );
        return false;
    }
    if output.join("lab.html").exists() {
        eprintln!("[xtask] diagnostic lab page must not enter the public artifact");
        return false;
    }
    eprintln!("[xtask] packaged browser Preview at {}", output.display());
    true
}

fn bump_patch(args: &[String]) -> bool {
    if !args.is_empty() {
        eprintln!("usage: cargo xtask bump-patch");
        return false;
    }

    match bump_patch_in_workspace(&workspace_root()) {
        Ok(version) => {
            eprintln!("[xtask] release version advanced to {version}");
            println!("{version}");
            true
        }
        Err(error) => {
            eprintln!("[xtask] cannot bump release version: {error}");
            false
        }
    }
}

fn bump_patch_in_workspace(root: &Path) -> Result<semver::Version, String> {
    use std::fs;

    let cargo_path = root.join("Cargo.toml");
    let packager_path = root.join("Packager.toml");
    let lock_path = root.join("Cargo.lock");
    let cargo_original = fs::read(&cargo_path)
        .map_err(|error| format!("cannot read {}: {error}", cargo_path.display()))?;
    let packager_original = fs::read(&packager_path)
        .map_err(|error| format!("cannot read {}: {error}", packager_path.display()))?;
    let lock_original = fs::read(&lock_path)
        .map_err(|error| format!("cannot read {}: {error}", lock_path.display()))?;
    let cargo_source = std::str::from_utf8(&cargo_original)
        .map_err(|error| format!("{} is not UTF-8: {error}", cargo_path.display()))?;
    let packager_source = std::str::from_utf8(&packager_original)
        .map_err(|error| format!("{} is not UTF-8: {error}", packager_path.display()))?;
    let (cargo_updated, packager_updated, next) =
        bump_patch_sources(cargo_source, packager_source)?;

    if let Err(error) = fs::write(&cargo_path, cargo_updated.as_bytes()) {
        restore_release_version_files(
            &cargo_path,
            &cargo_original,
            &packager_path,
            &packager_original,
            &lock_path,
            &lock_original,
        );
        return Err(format!("cannot write {}: {error}", cargo_path.display()));
    }
    if let Err(error) = fs::write(&packager_path, packager_updated.as_bytes()) {
        restore_release_version_files(
            &cargo_path,
            &cargo_original,
            &packager_path,
            &packager_original,
            &lock_path,
            &lock_original,
        );
        return Err(format!("cannot write {}: {error}", packager_path.display()));
    }

    let metadata = Command::new("cargo")
        .current_dir(root)
        .args(["metadata", "--format-version", "1"])
        .output();
    let metadata = match metadata {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            restore_release_version_files(
                &cargo_path,
                &cargo_original,
                &packager_path,
                &packager_original,
                &lock_path,
                &lock_original,
            );
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(format!(
                "cargo metadata failed with exit {:?}: {detail}",
                output.status.code()
            ));
        }
        Err(error) => {
            restore_release_version_files(
                &cargo_path,
                &cargo_original,
                &packager_path,
                &packager_original,
                &lock_path,
                &lock_original,
            );
            return Err(format!("cannot run cargo metadata: {error}"));
        }
    };

    if let Err(error) = metadata_uses_version(&metadata.stdout, &next) {
        restore_release_version_files(
            &cargo_path,
            &cargo_original,
            &packager_path,
            &packager_original,
            &lock_path,
            &lock_original,
        );
        return Err(error);
    }
    Ok(next)
}

fn bump_patch_sources(
    cargo_source: &str,
    packager_source: &str,
) -> Result<(String, String, semver::Version), String> {
    use semver::Version;
    use toml_edit::{DocumentMut, value};

    let mut cargo = cargo_source
        .parse::<DocumentMut>()
        .map_err(|error| format!("Cargo.toml is invalid TOML: {error}"))?;
    let mut packager = packager_source
        .parse::<DocumentMut>()
        .map_err(|error| format!("Packager.toml is invalid TOML: {error}"))?;
    let cargo_version = cargo
        .get("workspace")
        .and_then(toml_edit::Item::as_table)
        .and_then(|workspace| workspace.get("package"))
        .and_then(toml_edit::Item::as_table)
        .and_then(|package| package.get("version"))
        .and_then(toml_edit::Item::as_str)
        .ok_or_else(|| "Cargo.toml is missing [workspace.package].version".to_owned())?;
    let packager_version = packager
        .get("version")
        .and_then(toml_edit::Item::as_str)
        .ok_or_else(|| "Packager.toml is missing top-level version".to_owned())?;
    if cargo_version != packager_version {
        return Err(format!(
            "Cargo.toml version {cargo_version} does not match Packager.toml {packager_version}"
        ));
    }
    let current = Version::parse(cargo_version)
        .map_err(|error| format!("workspace version is not valid SemVer: {error}"))?;
    if !current.pre.is_empty() || !current.build.is_empty() {
        return Err(format!(
            "patch release requires a plain X.Y.Z version, found {current}"
        ));
    }
    let patch = current
        .patch
        .checked_add(1)
        .ok_or_else(|| format!("patch version overflow at {current}"))?;
    let next = Version::new(current.major, current.minor, patch);

    cargo["workspace"]["package"]["version"] = value(next.to_string());
    packager["version"] = value(next.to_string());
    Ok((cargo.to_string(), packager.to_string(), next))
}

fn metadata_uses_version(bytes: &[u8], expected: &semver::Version) -> Result<(), String> {
    let metadata: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("cargo metadata returned invalid JSON: {error}"))?;
    let packages = metadata
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "cargo metadata omitted packages".to_owned())?;
    let workspace_members = metadata
        .get("workspace_members")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "cargo metadata omitted workspace_members".to_owned())?;
    if workspace_members.is_empty() {
        return Err("cargo metadata returned no workspace members".to_owned());
    }
    let expected = expected.to_string();
    for member in workspace_members {
        let member = member
            .as_str()
            .ok_or_else(|| "cargo metadata returned a non-string workspace member".to_owned())?;
        let package = packages
            .iter()
            .find(|package| package.get("id").and_then(serde_json::Value::as_str) == Some(member))
            .ok_or_else(|| format!("cargo metadata omitted workspace package {member}"))?;
        let name = package
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("<unknown>");
        let version = package
            .get("version")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("cargo metadata omitted the version for {name}"))?;
        if version != expected {
            return Err(format!(
                "cargo metadata still reports {name} {version}; expected {expected}"
            ));
        }
    }
    Ok(())
}

fn restore_release_version_files(
    cargo_path: &Path,
    cargo_original: &[u8],
    packager_path: &Path,
    packager_original: &[u8],
    lock_path: &Path,
    lock_original: &[u8],
) {
    for (path, contents) in [
        (cargo_path, cargo_original),
        (packager_path, packager_original),
        (lock_path, lock_original),
    ] {
        if let Err(error) = std::fs::write(path, contents) {
            eprintln!(
                "[xtask] warning: cannot restore release file {}: {error}",
                path.display()
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseBuildKind {
    Installed,
    Portable,
    StoreMsix,
}

#[derive(Debug, PartialEq, Eq)]
struct ReleaseBuildRequest {
    target: Option<String>,
    kind: ReleaseBuildKind,
}

fn parse_release_build_args(args: &[String]) -> Result<ReleaseBuildRequest, ()> {
    match args {
        [] => Ok(ReleaseBuildRequest {
            target: None,
            kind: ReleaseBuildKind::Installed,
        }),
        [flag] if flag == "--portable" => Ok(ReleaseBuildRequest {
            target: None,
            kind: ReleaseBuildKind::Portable,
        }),
        [flag] if flag == "--store-msix" => Ok(ReleaseBuildRequest {
            target: None,
            kind: ReleaseBuildKind::StoreMsix,
        }),
        [flag, target] if flag == "--target" => Ok(ReleaseBuildRequest {
            target: Some(target.clone()),
            kind: ReleaseBuildKind::Installed,
        }),
        _ => Err(()),
    }
}

fn build_update_disabled_windows_release(
    target: Option<&str>,
    kind: ReleaseBuildKind,
    installed_update_settings: &[&str],
) -> bool {
    let label = match kind {
        ReleaseBuildKind::Portable => "Portable",
        ReleaseBuildKind::StoreMsix => "Microsoft Store MSIX",
        ReleaseBuildKind::Installed => {
            eprintln!("[xtask] internal error: installed build routed to update-disabled path");
            return false;
        }
    };
    if !is_windows_target(target) {
        eprintln!("[xtask] the {label} release path is Windows-only");
        return false;
    }
    for &name in installed_update_settings {
        if std::env::var(name).is_ok_and(|value| !value.trim().is_empty()) {
            eprintln!(
                "[xtask] {label} release build must not configure installed-update setting {name}"
            );
            return false;
        }
    }
    if !verify_packaged_helpers(TARGETS)
        || !packager_version_matches()
        || !verify_windows_packaging_contract()
    {
        return false;
    }

    if !clear_store_build_receipt(target) {
        return false;
    }
    let purpose = match kind {
        ReleaseBuildKind::Portable => "Authenticode-ready Windows Portable binary",
        ReleaseBuildKind::StoreMsix => "Microsoft Store-managed Windows MSIX binary",
        ReleaseBuildKind::Installed => unreachable!(),
    };
    eprintln!("[xtask] building {purpose} (in-app updates disabled; all helpers required)");
    let mut command = Command::new("cargo");
    command
        .args(["build", "--release", "-p", "muxdock"])
        .env("MUXDOCK_REQUIRE_HELPERS", "1")
        .env_remove("MUXDOCK_REQUIRE_LINUX_HELPERS");
    for &name in installed_update_settings {
        command.env_remove(name);
    }
    match kind {
        ReleaseBuildKind::StoreMsix => {
            command.env(STORE_DISTRIBUTION_ENV, STORE_DISTRIBUTION_VALUE);
        }
        ReleaseBuildKind::Portable => {
            command.env_remove(STORE_DISTRIBUTION_ENV);
        }
        ReleaseBuildKind::Installed => unreachable!(),
    }
    let built = matches!(
        command.status(),
        Ok(status) if status.success()
    );
    if !built || !verify_windows_binary_for_target(target) {
        return false;
    }
    kind != ReleaseBuildKind::StoreMsix || write_store_build_receipt(target)
}

fn build_update_disabled_windows_installer(
    target: Option<&str>,
    installed_update_settings: &[&str],
) -> bool {
    if !is_windows_target(target) {
        eprintln!("[xtask] the update-disabled Windows installer path is Windows-only");
        return false;
    }
    if !verify_packaged_helpers(TARGETS)
        || !packager_version_matches()
        || !verify_windows_packaging_contract()
        || !clear_store_build_receipt(target)
    {
        return false;
    }

    eprintln!(
        "[xtask] building update-disabled Windows installer (native signing optional; all helpers required)"
    );
    let mut command = Command::new("cargo");
    command
        .args(["build", "--release", "-p", "muxdock"])
        .env("MUXDOCK_REQUIRE_HELPERS", "1")
        .env_remove(STORE_DISTRIBUTION_ENV);
    for &name in installed_update_settings {
        command.env_remove(name);
    }
    let built = matches!(command.status(), Ok(status) if status.success());
    built && verify_windows_binary_for_target(target)
}

/// Packager hook for updater-enabled artifacts and update-disabled Windows
/// installer, Portable, or Store binaries.
///
/// Updater-enabled builds require update configuration, an updater signing key,
/// and all four helpers. `MUXDOCK_UPDATE_DISABLED_WINDOWS=1` instead disables
/// updates and still requires all four helpers; native OS signing remains the
/// platform packager's responsibility. `--portable` and `--store-msix` require
/// all four helpers but keep the installed-MSI updater out of the binary. The
/// Portable runner may Authenticode-sign before archiving; the Store re-signs
/// an accepted MSIX. An explicit target lets multi-architecture macOS packaging
/// build the release binary for the artifact being assembled.
fn release_build(args: &[String]) -> bool {
    let Ok(request) = parse_release_build_args(args) else {
        eprintln!(
            "usage: cargo xtask release-build [--portable | --store-msix | --target <target-triple>]"
        );
        return false;
    };
    if let Err(error) = notices::verify(&workspace_root()) {
        eprintln!("[xtask] {error}");
        return false;
    }
    let target = request.target.as_deref();
    let required = [
        "MUXDOCK_UPDATE_ENDPOINT",
        "MUXDOCK_UPDATE_PUBKEY",
        "CARGO_PACKAGER_SIGN_PRIVATE_KEY",
        "CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD",
    ];

    let update_disabled_windows = match std::env::var("MUXDOCK_UPDATE_DISABLED_WINDOWS") {
        Ok(value) if value == "1" => true,
        Ok(_) => {
            eprintln!("[xtask] MUXDOCK_UPDATE_DISABLED_WINDOWS must be exactly 1 when set");
            return false;
        }
        Err(std::env::VarError::NotPresent) => false,
        Err(error) => {
            eprintln!("[xtask] cannot read MUXDOCK_UPDATE_DISABLED_WINDOWS: {error}");
            return false;
        }
    };

    if update_disabled_windows && request.kind != ReleaseBuildKind::Installed {
        eprintln!(
            "[xtask] MUXDOCK_UPDATE_DISABLED_WINDOWS=1 is only valid for the installed package"
        );
        return false;
    }

    if update_disabled_windows {
        return build_update_disabled_windows_installer(target, &required);
    }

    if request.kind != ReleaseBuildKind::Installed {
        return build_update_disabled_windows_release(target, request.kind, &required);
    }

    let signing = match installed_updater_signing(&|name| std::env::var(name).ok()) {
        Ok(signing) => signing,
        Err(error) => {
            eprintln!("[xtask] {error}");
            return false;
        }
    };

    let Ok(endpoint) = std::env::var("MUXDOCK_UPDATE_ENDPOINT") else {
        eprintln!("[xtask] release build requires MUXDOCK_UPDATE_ENDPOINT");
        return false;
    };
    if !endpoint.starts_with("https://") || !endpoint.contains("{{channel}}") {
        eprintln!("[xtask] MUXDOCK_UPDATE_ENDPOINT must be HTTPS and contain {{{{channel}}}}");
        return false;
    }
    if !verify_packaged_helpers(TARGETS) {
        return false;
    }
    if !packager_version_matches() {
        return false;
    }
    if is_windows_target(target) && !verify_windows_packaging_contract() {
        return false;
    }
    if is_windows_target(target) && !clear_store_build_receipt(target) {
        return false;
    }

    let target_label = target.unwrap_or("the host target");
    match signing {
        UpdaterSigning::Inline => {
            eprintln!("[xtask] building signed-update-enabled release binary for {target_label}");
        }
        UpdaterSigning::Detached => eprintln!(
            "[xtask] building update-enabled release binary for {target_label}; \
             the key holder signs the updater artifacts afterwards"
        ),
    }
    let mut command = Command::new("cargo");
    command.args(["build", "--release", "-p", "muxdock"]);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    let built = matches!(
        command
            .env("MUXDOCK_REQUIRE_HELPERS", "1")
            .env_remove(STORE_DISTRIBUTION_ENV)
            .status(),
        Ok(status) if status.success()
    );
    built && (!is_windows_target(target) || verify_windows_binary_for_target(target))
}

/// Who writes the updater `.sig` files of an installed (update-enabled) build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdaterSigning {
    /// cargo-packager signs while packaging, with the private key in this
    /// process's environment.
    Inline,
    /// The build embeds the endpoint and public key only. The machine that
    /// holds the private key signs the artifacts afterwards (ADR-0166 for the
    /// Mac build, ADR-0265 for the public CI build).
    Detached,
}

const DETACHED_UPDATER_SIGNING_ENV: &str = "MUXDOCK_DETACHED_UPDATER_SIGNING";
const UPDATER_PRIVATE_KEY_ENV: [&str; 2] = [
    "CARGO_PACKAGER_SIGN_PRIVATE_KEY",
    "CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD",
];

fn installed_updater_signing(
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<UpdaterSigning, String> {
    let filled = |name: &str| var(name).is_some_and(|value| !value.trim().is_empty());
    let detached = match var(DETACHED_UPDATER_SIGNING_ENV).as_deref() {
        None => false,
        Some("1") => true,
        Some(_) => {
            return Err(format!(
                "{DETACHED_UPDATER_SIGNING_ENV} must be exactly 1 when set"
            ));
        }
    };
    for name in ["MUXDOCK_UPDATE_ENDPOINT", "MUXDOCK_UPDATE_PUBKEY"] {
        if !filled(name) {
            return Err(format!("release build requires non-empty {name}"));
        }
    }
    if detached {
        if let Some(name) = UPDATER_PRIVATE_KEY_ENV
            .into_iter()
            .find(|name| filled(name))
        {
            return Err(format!(
                "{name} must not be set with {DETACHED_UPDATER_SIGNING_ENV}=1; \
                 sign the updater artifacts on the key holder"
            ));
        }
        return Ok(UpdaterSigning::Detached);
    }
    if let Some(name) = UPDATER_PRIVATE_KEY_ENV
        .into_iter()
        .find(|name| !filled(name))
    {
        return Err(format!(
            "release build requires non-empty {name} \
             (or {DETACHED_UPDATER_SIGNING_ENV}=1 to sign afterwards)"
        ));
    }
    Ok(UpdaterSigning::Inline)
}

fn is_windows_target(target: Option<&str>) -> bool {
    target.map_or(std::env::consts::OS == "windows", |triple| {
        triple.contains("windows")
    })
}

fn cargo_target_root() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || workspace_root().join("target"),
        |configured| {
            let configured = PathBuf::from(configured);
            if configured.is_absolute() {
                configured
            } else {
                workspace_root().join(configured)
            }
        },
    )
}

fn release_profile_dir(target: Option<&str>) -> PathBuf {
    let mut profile_dir = cargo_target_root();
    if let Some(target) = target {
        profile_dir.push(target);
    }
    profile_dir.push("release");
    profile_dir
}

fn clear_store_build_receipt(target: Option<&str>) -> bool {
    let receipt = release_profile_dir(target).join(STORE_BUILD_RECEIPT);
    match std::fs::remove_file(&receipt) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => {
            eprintln!(
                "[xtask] cannot remove stale Store build receipt {}: {error}",
                receipt.display()
            );
            false
        }
    }
}

fn write_store_build_receipt(target: Option<&str>) -> bool {
    let profile_dir = release_profile_dir(target);
    let binary = profile_dir.join("muxdock.exe");
    let bytes = match std::fs::read(&binary) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!(
                "[xtask] cannot hash Store executable {}: {error}",
                binary.display()
            );
            return false;
        }
    };
    let release_version = match semver::Version::parse(env!("CARGO_PKG_VERSION")) {
        Ok(version) => version,
        Err(error) => {
            eprintln!("[xtask] invalid workspace version: {error}");
            return false;
        }
    };
    let package_version = match microsoft_store_package_version(&release_version) {
        Ok(version) => version,
        Err(error) => {
            eprintln!("[xtask] {error}");
            return false;
        }
    };
    let receipt = serde_json::json!({
        "schema": 1,
        "distribution": STORE_DISTRIBUTION_VALUE,
        "releaseVersion": release_version.to_string(),
        "packageVersion": package_version,
        "executableSha256": sha256_hex(&bytes),
    });
    let mut encoded = match serde_json::to_vec_pretty(&receipt) {
        Ok(encoded) => encoded,
        Err(error) => {
            eprintln!("[xtask] cannot serialize Store build receipt: {error}");
            return false;
        }
    };
    encoded.push(b'\n');
    let path = profile_dir.join(STORE_BUILD_RECEIPT);
    if let Err(error) = std::fs::write(&path, encoded) {
        eprintln!(
            "[xtask] cannot write Store build receipt {}: {error}",
            path.display()
        );
        return false;
    }
    eprintln!("[xtask] Store build receipt written to {}", path.display());
    true
}

fn verify_windows_binary_for_target(target: Option<&str>) -> bool {
    let Some(expected_machine) = windows_machine_for_target(target) else {
        eprintln!(
            "[xtask] unsupported Windows release architecture: {}",
            target
                .and_then(|triple| triple.split('-').next())
                .unwrap_or(std::env::consts::ARCH)
        );
        return false;
    };
    let profile_dir = release_profile_dir(target);
    let binary = profile_dir.join("muxdock.exe");
    verify_windows_binary(&binary, expected_machine) && verify_windows_angle_runtime(&profile_dir)
}

fn verify_windows_runtime(args: &[String]) -> bool {
    let [directory] = args else {
        eprintln!("usage: cargo xtask verify-windows-runtime <directory>");
        return false;
    };
    let directory = PathBuf::from(directory);
    let directory = if directory.is_absolute() {
        directory
    } else {
        workspace_root().join(directory)
    };
    verify_windows_binary(&directory.join("muxdock.exe"), PE_MACHINE_AMD64)
        && verify_windows_angle_runtime(&directory)
}

fn store_msix_version(args: &[String]) -> bool {
    if !args.is_empty() {
        eprintln!("usage: cargo xtask store-msix-version");
        return false;
    }
    if !packager_version_matches() {
        return false;
    }
    let release = match semver::Version::parse(env!("CARGO_PKG_VERSION")) {
        Ok(version) => version,
        Err(error) => {
            eprintln!("[xtask] invalid workspace version: {error}");
            return false;
        }
    };
    match microsoft_store_package_version(&release) {
        Ok(version) => {
            println!("{version}");
            true
        }
        Err(error) => {
            eprintln!("[xtask] {error}");
            false
        }
    }
}

fn microsoft_store_package_version(version: &semver::Version) -> Result<String, String> {
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err(format!(
            "Microsoft Store packaging requires a plain X.Y.Z version, found {version}"
        ));
    }
    let major = version
        .major
        .checked_add(1)
        .ok_or_else(|| format!("Microsoft Store major version overflow at {version}"))?;
    let max = u64::from(u16::MAX);
    if major > max || version.minor > max || version.patch > max {
        return Err(format!(
            "Microsoft Store package components must fit 0..=65535 after the major offset: {version}"
        ));
    }
    Ok(format!("{major}.{}.{}.0", version.minor, version.patch))
}

fn render_store_assets(args: &[String]) -> bool {
    let [directory] = args else {
        eprintln!("usage: cargo xtask render-store-assets <directory>");
        return false;
    };
    let directory = PathBuf::from(directory);
    let directory = if directory.is_absolute() {
        directory
    } else {
        workspace_root().join(directory)
    };
    if let Err(error) = std::fs::create_dir_all(&directory) {
        eprintln!(
            "[xtask] cannot create Store asset directory {}: {error}",
            directory.display()
        );
        return false;
    }
    let source_path = workspace_root().join("assets").join("app-icon.svg");
    let source = match std::fs::read(&source_path) {
        Ok(source) => source,
        Err(error) => {
            eprintln!(
                "[xtask] cannot read Store icon source {}: {error}",
                source_path.display()
            );
            return false;
        }
    };
    let tree = match resvg::usvg::Tree::from_data(&source, &resvg::usvg::Options::default()) {
        Ok(tree) => tree,
        Err(error) => {
            eprintln!("[xtask] cannot parse Store icon SVG: {error}");
            return false;
        }
    };
    for &(name, size) in STORE_ASSETS {
        let bytes = match render_store_asset(&tree, size) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("[xtask] cannot render {name}: {error}");
                return false;
            }
        };
        let path = directory.join(name);
        if let Err(error) = std::fs::write(&path, bytes) {
            eprintln!("[xtask] cannot write {}: {error}", path.display());
            return false;
        }
        eprintln!("[xtask] rendered {} ({size}x{size})", path.display());
    }
    true
}

fn render_store_asset(tree: &resvg::usvg::Tree, size: u16) -> Result<Vec<u8>, String> {
    let pixel_size = u32::from(size);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixel_size, pixel_size)
        .ok_or_else(|| format!("cannot allocate {size}x{size} pixmap"))?;
    let tree_size = tree.size();
    let transform = resvg::tiny_skia::Transform::from_scale(
        f32::from(size) / tree_size.width(),
        f32::from(size) / tree_size.height(),
    );
    resvg::render(tree, transform, &mut pixmap.as_mut());
    pixmap
        .encode_png()
        .map_err(|error| format!("PNG encoding failed: {error}"))
}

fn windows_machine_for_target(target: Option<&str>) -> Option<u16> {
    match target
        .and_then(|triple| triple.split('-').next())
        .unwrap_or(std::env::consts::ARCH)
    {
        "x86_64" => Some(PE_MACHINE_AMD64),
        "aarch64" => Some(PE_MACHINE_ARM64),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct WindowsPeInfo {
    machine: u16,
    operating_system_version: (u16, u16),
    subsystem_version: (u16, u16),
    subsystem: u16,
}

fn verify_windows_binary(path: &Path, expected_machine: u16) -> bool {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!(
                "[xtask] cannot read Windows release binary {}: {error}",
                path.display()
            );
            return false;
        }
    };
    match verify_windows_binary_bytes(&bytes, expected_machine) {
        Ok(info) => {
            let architecture = match info.machine {
                PE_MACHINE_AMD64 => "x86-64",
                PE_MACHINE_ARM64 => "ARM64",
                _ => "unknown",
            };
            eprintln!(
                "[xtask] Windows release contract verified: {architecture}, PE OS {}.{}, GUI subsystem {}.{}, Windows 10 manifest, static MSVC runtime ({})",
                info.operating_system_version.0,
                info.operating_system_version.1,
                info.subsystem_version.0,
                info.subsystem_version.1,
                path.display()
            );
            true
        }
        Err(error) => {
            eprintln!(
                "[xtask] Windows release contract failed for {}: {error}",
                path.display()
            );
            false
        }
    }
}

fn verify_windows_binary_bytes(
    bytes: &[u8],
    expected_machine: u16,
) -> Result<WindowsPeInfo, String> {
    if bytes.get(..2) != Some(b"MZ") {
        return Err("missing DOS MZ header".to_owned());
    }
    let pe_offset = usize::try_from(read_u32(bytes, 0x3C)?).map_err(|_| "PE offset overflow")?;
    if bytes.get(pe_offset..pe_offset.saturating_add(4)) != Some(b"PE\0\0") {
        return Err("missing PE signature".to_owned());
    }
    let coff_offset = pe_offset
        .checked_add(4)
        .ok_or_else(|| "COFF header offset overflow".to_owned())?;
    let machine = read_u16(bytes, coff_offset)?;
    if !matches!(machine, PE_MACHINE_AMD64 | PE_MACHINE_ARM64) {
        return Err(format!("unsupported PE machine 0x{machine:04X}"));
    }
    if machine != expected_machine {
        return Err(format!(
            "PE machine is 0x{machine:04X}, expected 0x{expected_machine:04X}"
        ));
    }
    let optional_size = usize::from(read_u16(bytes, coff_offset + 16)?);
    let optional_offset = coff_offset
        .checked_add(20)
        .ok_or_else(|| "optional header offset overflow".to_owned())?;
    if optional_size < 72
        || optional_offset
            .checked_add(optional_size)
            .is_none_or(|end| end > bytes.len())
    {
        return Err("truncated PE optional header".to_owned());
    }
    let magic = read_u16(bytes, optional_offset)?;
    if magic != PE_MAGIC_64 {
        return Err(format!("expected 64-bit PE32+ magic, found 0x{magic:04X}"));
    }
    let operating_system_version = (
        read_u16(bytes, optional_offset + 40)?,
        read_u16(bytes, optional_offset + 42)?,
    );
    let subsystem_version = (
        read_u16(bytes, optional_offset + 48)?,
        read_u16(bytes, optional_offset + 50)?,
    );
    let subsystem = read_u16(bytes, optional_offset + 68)?;
    if operating_system_version != (10, 0) {
        return Err(format!(
            "PE operating-system version is {}.{}, expected 10.0",
            operating_system_version.0, operating_system_version.1
        ));
    }
    if subsystem_version != (10, 0) {
        return Err(format!(
            "PE subsystem version is {}.{}, expected 10.0",
            subsystem_version.0, subsystem_version.1
        ));
    }
    if subsystem != PE_SUBSYSTEM_WINDOWS_GUI {
        return Err(format!(
            "PE subsystem is {subsystem}, expected Windows GUI ({PE_SUBSYSTEM_WINDOWS_GUI})"
        ));
    }
    if !contains_bytes(bytes, WINDOWS_10_SUPPORTED_OS_ID.as_bytes()) {
        return Err("embedded manifest lacks the Windows 10 supportedOS identifier".to_owned());
    }
    if !contains_bytes(bytes, WINDOWS_APP_ID.as_bytes()) {
        return Err("embedded manifest lacks the MuxDock application identity".to_owned());
    }
    if let Some(runtime) = DYNAMIC_MSVC_RUNTIME_DLLS
        .iter()
        .find(|runtime| contains_ascii_case_insensitive(bytes, runtime))
    {
        return Err(format!(
            "binary dynamically imports {} instead of using the static MSVC runtime",
            String::from_utf8_lossy(runtime)
        ));
    }
    Ok(WindowsPeInfo {
        machine,
        operating_system_version,
        subsystem_version,
        subsystem,
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let value = bytes
        .get(offset..offset.saturating_add(2))
        .ok_or_else(|| format!("truncated PE field at offset 0x{offset:X}"))?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let value = bytes
        .get(offset..offset.saturating_add(4))
        .ok_or_else(|| format!("truncated PE field at offset 0x{offset:X}"))?;
    Ok(u32::from_le_bytes([value[0], value[1], value[2], value[3]]))
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

fn verify_windows_angle_runtime(directory: &Path) -> bool {
    for (name, expected_sha256) in ANGLE_X64_RUNTIME {
        let path = directory.join(name);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!(
                    "[xtask] required ANGLE runtime is missing at {}: {error}",
                    path.display()
                );
                return false;
            }
        };
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != *expected_sha256 {
            eprintln!(
                "[xtask] ANGLE runtime hash mismatch for {}: got {actual_sha256}, expected {expected_sha256}",
                path.display()
            );
            return false;
        }
    }
    eprintln!(
        "[xtask] pinned ANGLE D3D11 runtime verified ({})",
        directory.display()
    );
    true
}

fn wix_payload_file(
    document: &roxmltree::Document<'_>,
    name: &str,
) -> Result<(PathBuf, String), String> {
    let mut matching = document.descendants().filter(|node| {
        node.is_element()
            && node.tag_name().name() == "File"
            && node
                .attribute("Name")
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
    });
    let file = matching
        .next()
        .ok_or_else(|| format!("MSI File table has no {name}"))?;
    if matching.next().is_some() {
        return Err(format!("MSI File table has more than one {name}"));
    }
    let source = file
        .attribute("Source")
        .map(PathBuf::from)
        .ok_or_else(|| format!("MSI File entry for {name} has no extracted Source"))?;
    let install_directory = file
        .ancestors()
        .find(|node| node.is_element() && node.tag_name().name() == "Directory")
        .and_then(|directory| directory.attribute("Id"))
        .map(str::to_owned)
        .ok_or_else(|| format!("MSI File entry for {name} has no parent Directory"))?;
    Ok((source, install_directory))
}

fn verify_windows_angle_runtime_in_msi(
    document: &roxmltree::Document<'_>,
    executable_directory: &str,
) -> bool {
    for (name, expected_sha256) in ANGLE_X64_RUNTIME {
        let (path, install_directory) = match wix_payload_file(document, name) {
            Ok(payload) => payload,
            Err(error) => {
                eprintln!("[xtask] {error}");
                return false;
            }
        };
        if install_directory != executable_directory {
            eprintln!(
                "[xtask] final MSI installs {name} in {install_directory}, not beside muxdock.exe in {executable_directory}"
            );
            return false;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!(
                    "[xtask] cannot read extracted ANGLE runtime {}: {error}",
                    path.display()
                );
                return false;
            }
        };
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != *expected_sha256 {
            eprintln!(
                "[xtask] final MSI ANGLE hash mismatch for {name}: got {actual_sha256}, expected {expected_sha256}"
            );
            return false;
        }
    }
    eprintln!("[xtask] final MSI carries the pinned ANGLE runtime beside muxdock.exe");
    true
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

fn wix_xml(source: &str) -> Option<&str> {
    let start = source.find("<Wix")?;
    let end = source.rfind("</Wix>")? + "</Wix>".len();
    Some(&source[start..end])
}

fn wix_has_windows_10_21h2_condition(source: &str) -> bool {
    let Some(xml) = wix_xml(source) else {
        return false;
    };
    let Ok(document) = roxmltree::Document::parse(xml) else {
        return false;
    };
    let condition =
        format!("Installed OR (VersionNT64 AND {WINDOWS_BUILD_PROPERTY} >= {WINDOWS_MIN_BUILD})");
    let has_condition = document.descendants().any(|node| {
        node.has_tag_name("Condition")
            && node.text().is_some_and(|text| {
                text.split_whitespace().collect::<Vec<_>>().join(" ") == condition
            })
    });
    let Some(property) = document.descendants().find(|node| {
        node.has_tag_name("Property") && node.attribute("Id") == Some(WINDOWS_BUILD_PROPERTY)
    }) else {
        return false;
    };
    let has_search = property.children().any(|node| {
        node.has_tag_name("RegistrySearch")
            && node.attribute("Id") == Some(WINDOWS_BUILD_SEARCH_ID)
            && node.attribute("Root") == Some("HKLM")
            && node.attribute("Key") == Some(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            && node.attribute("Name") == Some("CurrentBuildNumber")
            && node.attribute("Type") == Some("raw")
            && node.attribute("Win64") == Some("yes")
    });

    has_condition && property.attribute("Secure") == Some("yes") && has_search
}

/// Whether the installer UI hides cargo-packager's launch checkbox on the
/// exit dialog and keeps Finish from launching the app. Windows Installer
/// enforces redirection trust on itself and children inherit it, so an app it
/// starts cannot traverse user-created junctions in any terminal (ADR-0211).
fn wix_disables_launch_after_install(source: &str) -> bool {
    let Some(xml) = wix_xml(source) else {
        return false;
    };
    let Ok(document) = roxmltree::Document::parse(xml) else {
        return false;
    };
    let sets_property = |id: &str, property: &str, value: &str| {
        let defined = document.descendants().any(|node| {
            node.has_tag_name("CustomAction")
                && node.attribute("Id") == Some(id)
                && node.attribute("Property") == Some(property)
                && node.attribute("Value") == Some(value)
        });
        let scheduled_in_ui = document.descendants().any(|node| {
            node.has_tag_name("Custom")
                && node.attribute("Action") == Some(id)
                && node.text().is_none_or(|text| text.trim().is_empty())
                && node
                    .parent()
                    .is_some_and(|parent| parent.has_tag_name("InstallUISequence"))
        });
        defined && scheduled_in_ui
    };
    sets_property(
        "MuxDockHideLaunchCheckbox",
        "WIXUI_EXITDIALOGOPTIONALCHECKBOXTEXT",
        "[MUXDOCK_UNSET_PROPERTY]",
    ) && sets_property(
        "MuxDockSkipLaunchOnFinish",
        "WIXUI_EXITDIALOGOPTIONALCHECKBOX",
        "0",
    )
}

fn verify_windows_packaging_contract() -> bool {
    let root = workspace_root();
    let cargo_config_path = root.join(".cargo").join("config.toml");
    let manifest_path = root
        .join("packaging")
        .join("windows")
        .join("muxdock.manifest");
    let packager_path = root.join("Packager.toml");

    let Ok(cargo_config) = std::fs::read_to_string(&cargo_config_path) else {
        eprintln!(
            "[xtask] Cargo target config is missing: {}",
            cargo_config_path.display()
        );
        return false;
    };
    if !cargo_config.contains("\"windows_angle\"") {
        eprintln!("[xtask] .cargo/config.toml must compile Windows wgpu-hal with windows_angle");
        return false;
    }

    let Ok(manifest) = std::fs::read_to_string(&manifest_path) else {
        eprintln!(
            "[xtask] Windows application manifest is missing: {}",
            manifest_path.display()
        );
        return false;
    };
    if !manifest.contains(WINDOWS_10_SUPPORTED_OS_ID) || !manifest.contains(WINDOWS_APP_ID) {
        eprintln!("[xtask] Windows application manifest lacks the Win10 compatibility contract");
        return false;
    }
    let Ok(packager) = std::fs::read_to_string(&packager_path) else {
        eprintln!("[xtask] Packager.toml is missing");
        return false;
    };
    if !packager.contains("[wix]")
        || !packager.contains("fragments =")
        || !packager.contains("custom-action-refs = [\"MuxDockWindows10LinkAnchor\"]")
        || !packager.contains("<CustomAction Id=\"MuxDockWindows10LinkAnchor\"")
        || !wix_has_windows_10_21h2_condition(&packager)
    {
        eprintln!(
            "[xtask] Packager.toml must embed the Windows 10 21H2 build {WINDOWS_MIN_BUILD}+ WiX condition"
        );
        return false;
    }
    if !wix_disables_launch_after_install(&packager) {
        eprintln!(
            "[xtask] Packager.toml must hide the MSI's \"Launch MuxDock\" exit checkbox (redirection trust)"
        );
        return false;
    }
    for (name, _) in ANGLE_X64_RUNTIME {
        let source = format!("src = \"target/release/{name}\"");
        let target = format!("target = \"{name}\"");
        if !packager.contains(&source) || !packager.contains(&target) {
            eprintln!("[xtask] Packager.toml must install {name} beside muxdock.exe");
            return false;
        }
    }
    if !packager.contains("target = \"licenses/ANGLE.txt\"") {
        eprintln!("[xtask] Packager.toml must include the ANGLE license");
        return false;
    }
    let muxdock_license = "{ src = \"LICENSE\", target = \"licenses/MuxDock.txt\" }";
    let crate_notices = format!(
        "{{ src = \"{}\", target = \"licenses/ThirdPartyNotices.txt\" }}",
        notices::NOTICES_PATH
    );
    if !packager.contains(muxdock_license) || !packager.contains(&crate_notices) {
        eprintln!(
            "[xtask] Packager.toml must ship the MuxDock license and the third-party notices"
        );
        return false;
    }
    let angle_source = root
        .join("packaging")
        .join("windows")
        .join("angle")
        .join("x64");
    verify_windows_angle_runtime(&angle_source)
}

/// Installer-level checks on the decompiled MSI source.
fn verify_decompiled_msi_contract(wix: &str) -> bool {
    if !wix_has_windows_10_21h2_condition(wix) {
        eprintln!("[xtask] final MSI lacks the Windows 10 21H2 launch condition");
        return false;
    }
    if !wix.contains("Platform=\"x64\"") {
        eprintln!("[xtask] final Windows installer is not an x64 MSI");
        return false;
    }
    if !wix_disables_launch_after_install(wix) {
        eprintln!("[xtask] final MSI still offers to launch MuxDock from Windows Installer");
        return false;
    }
    true
}

fn verify_windows_msi(args: &[String]) -> bool {
    let msi = match args {
        [] => workspace_root()
            .join("target")
            .join("packager")
            .join(format!(
                "muxdock_{}_x64_en-US.msi",
                env!("CARGO_PKG_VERSION")
            )),
        [msi] => PathBuf::from(msi),
        _ => {
            eprintln!("usage: cargo xtask verify-windows-msi [installer.msi]");
            return false;
        }
    };
    if !verify_windows_packaging_contract() {
        return false;
    }
    // WiX 3.11 cannot consume the extended-length `\\?\` paths returned by
    // `canonicalize` on Windows. Resolve relative paths without introducing
    // that prefix, then let dark.exe open the ordinary absolute path.
    let msi = if msi.is_absolute() {
        msi
    } else {
        workspace_root().join(msi)
    };
    if !msi.is_file() {
        eprintln!("[xtask] MSI path is not a file: {}", msi.display());
        return false;
    }
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let scratch =
        std::env::temp_dir().join(format!("muxdock-msi-verify-{}-{nonce}", std::process::id()));
    let extracted = scratch.join("files");
    let decompiled = scratch.join("installer.wxs");
    if let Err(error) = std::fs::create_dir_all(&extracted) {
        eprintln!("[xtask] cannot create MSI verification directory: {error}");
        return false;
    }
    let dark = windows_wix_dark_path();
    let status = Command::new(&dark)
        .current_dir(workspace_root())
        .arg("-nologo")
        .arg("-x")
        .arg(&extracted)
        .arg(&msi)
        .arg(&decompiled)
        .status();
    if !matches!(status, Ok(status) if status.success()) {
        eprintln!(
            "[xtask] WiX dark.exe could not decompile {} (looked for {})",
            msi.display(),
            dark.display()
        );
        return false;
    }
    let Ok(wix) = std::fs::read_to_string(&decompiled) else {
        eprintln!(
            "[xtask] WiX decompiler did not produce {}",
            decompiled.display()
        );
        return false;
    };
    if !verify_decompiled_msi_contract(&wix) {
        return false;
    }
    let document = match roxmltree::Document::parse(&wix) {
        Ok(document) => document,
        Err(error) => {
            eprintln!("[xtask] WiX decompiler output is not valid XML: {error}");
            return false;
        }
    };
    let (payload, executable_directory) = match wix_payload_file(&document, "muxdock.exe") {
        Ok(payload) => payload,
        Err(error) => {
            eprintln!("[xtask] {error}");
            return false;
        }
    };
    if !verify_windows_binary(&payload, PE_MACHINE_AMD64) {
        return false;
    }
    if !verify_windows_angle_runtime_in_msi(&document, &executable_directory) {
        eprintln!("[xtask] final MSI does not carry the pinned ANGLE runtime beside muxdock.exe");
        return false;
    }
    eprintln!("[xtask] Windows 10 21H2 MSI verified: {}", msi.display());
    if let Err(error) = std::fs::remove_dir_all(&scratch) {
        eprintln!(
            "[xtask] warning: could not remove verification directory {}: {error}",
            scratch.display()
        );
    }
    true
}

fn windows_wix_dark_path() -> PathBuf {
    if let Some(path) = std::env::var_os("MUXDOCK_WIX_DARK") {
        return PathBuf::from(path);
    }
    std::env::var_os("LOCALAPPDATA").map_or_else(
        || PathBuf::from("dark.exe"),
        |local| {
            PathBuf::from(local)
                .join(".cargo-packager")
                .join("WixTools")
                .join("dark.exe")
        },
    )
}

fn packager_version_matches() -> bool {
    let path = workspace_root().join("Packager.toml");
    let Ok(config) = std::fs::read_to_string(&path) else {
        eprintln!("[xtask] Packager.toml is missing");
        return false;
    };
    let configured = config.lines().find_map(|line| {
        let value = line.trim().strip_prefix("version =")?.trim();
        value.strip_prefix('"')?.strip_suffix('"')
    });
    if configured != Some(env!("CARGO_PKG_VERSION")) {
        eprintln!(
            "[xtask] Packager.toml version {:?} does not match workspace {}",
            configured,
            env!("CARGO_PKG_VERSION")
        );
        return false;
    }
    true
}

fn verify_packaged_helpers(targets: &[(&str, &str)]) -> bool {
    use std::fs;
    use std::io::Read as _;

    use flate2::read::GzDecoder;
    use muxdock_helper_proto::{PROTOCOL_VERSION, find_stamped_protocol};

    let helpers_dir = workspace_root().join("target").join("helpers");
    for (triple, _) in targets {
        let path = helpers_dir.join(triple).join("muxdock-helper.gz");
        let Ok(compressed) = fs::read(&path) else {
            eprintln!("[xtask] release helper missing: {}", path.display());
            return false;
        };
        let mut binary = Vec::new();
        if let Err(error) = GzDecoder::new(compressed.as_slice()).read_to_end(&mut binary) {
            eprintln!("[xtask] invalid helper gzip {}: {error}", path.display());
            return false;
        }
        match find_stamped_protocol(&binary) {
            Some(version) if version == PROTOCOL_VERSION => {}
            Some(version) => {
                eprintln!(
                    "[xtask] {triple} helper protocol v{version} != client v{PROTOCOL_VERSION}"
                );
                return false;
            }
            None => {
                eprintln!("[xtask] {triple} helper has no protocol stamp");
                return false;
            }
        }
    }
    eprintln!(
        "[xtask] all {} packaged helpers speak protocol v{}",
        targets.len(),
        PROTOCOL_VERSION
    );
    true
}

fn update_manifest(args: &[String]) -> bool {
    use std::ffi::OsString;
    use std::fs;

    use semver::Version;
    use serde_json::{Map, Value, json};
    use url::Url;

    if !(5..=7).contains(&args.len()) {
        eprintln!(
            "usage: cargo xtask update-manifest <base-url> <output.json> <windows-wix> <macos-x86_64-app> <macos-aarch64-app> [notes-file] [pub-date-rfc3339]"
        );
        return false;
    }
    let Ok(version) = Version::parse(env!("CARGO_PKG_VERSION")) else {
        eprintln!("[xtask] workspace version is not valid SemVer");
        return false;
    };
    let Ok(mut base_url) = Url::parse(&args[0]) else {
        eprintln!("[xtask] base URL is invalid");
        return false;
    };
    if base_url.scheme() != "https" {
        eprintln!("[xtask] release artifact base URL must use HTTPS");
        return false;
    }
    if !base_url.path().ends_with('/') {
        let with_slash = format!("{}/", base_url.path());
        base_url.set_path(&with_slash);
    }

    let artifacts = [
        ("windows-x86_64", "wix", PathBuf::from(&args[2])),
        ("macos-x86_64", "app", PathBuf::from(&args[3])),
        ("macos-aarch64", "app", PathBuf::from(&args[4])),
    ];
    let mut platforms = Map::new();
    for (target, format, artifact) in artifacts {
        if !artifact.is_file() {
            eprintln!("[xtask] update artifact missing: {}", artifact.display());
            return false;
        }
        let mut signature_name = OsString::from(artifact.as_os_str());
        signature_name.push(".sig");
        let signature_path = PathBuf::from(signature_name);
        let Ok(signature) = fs::read_to_string(&signature_path) else {
            eprintln!(
                "[xtask] update signature missing: {}",
                signature_path.display()
            );
            return false;
        };
        let Some(file_name) = artifact.file_name().and_then(|name| name.to_str()) else {
            eprintln!(
                "[xtask] artifact filename is not UTF-8: {}",
                artifact.display()
            );
            return false;
        };
        let Ok(url) = base_url.join(file_name) else {
            eprintln!("[xtask] cannot append artifact filename to base URL");
            return false;
        };
        platforms.insert(
            target.to_owned(),
            json!({
                "url": url.to_string(),
                "signature": signature.trim(),
                "format": format,
            }),
        );
    }

    let mut manifest = Map::new();
    manifest.insert("version".to_owned(), Value::String(version.to_string()));
    if let Some(notes_path) = args.get(5) {
        let Ok(notes) = fs::read_to_string(notes_path) else {
            eprintln!("[xtask] cannot read release notes from {notes_path}");
            return false;
        };
        manifest.insert("notes".to_owned(), Value::String(notes));
    }
    if let Some(pub_date) = args.get(6) {
        manifest.insert("pub_date".to_owned(), Value::String(pub_date.clone()));
    }
    manifest.insert("platforms".to_owned(), Value::Object(platforms));

    let output = PathBuf::from(&args[1]);
    let Ok(serialized) = serde_json::to_vec_pretty(&Value::Object(manifest)) else {
        eprintln!("[xtask] cannot serialize update manifest");
        return false;
    };
    if let Err(error) = fs::write(&output, serialized) {
        eprintln!("[xtask] cannot write {}: {error}", output.display());
        return false;
    }
    eprintln!("[xtask] wrote signed update manifest {}", output.display());
    true
}

fn helper_cli(args: Vec<String>) -> ExitCode {
    use std::process::Command;

    use muxdock_platform::remote::client::RemoteClient;

    let mut it = args.into_iter();
    let Some(sub) = it.next() else {
        eprintln!("usage: cargo xtask helper-cli {{upload|download|list-claude-sessions}} ...");
        return ExitCode::from(2);
    };

    let bin = match locate_local_helper() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[xtask] {e}");
            return ExitCode::from(1);
        }
    };
    let mut client = match RemoteClient::from_command(Command::new(&bin)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[xtask] spawn helper: {e}");
            return ExitCode::from(1);
        }
    };
    if let Err(e) = client.handshake("xtask-helper-cli") {
        eprintln!("[xtask] handshake: {e}");
        return ExitCode::from(1);
    }

    let rc = match sub.as_str() {
        "upload" => {
            let (Some(local), Some(remote)) = (it.next(), it.next()) else {
                eprintln!("usage: cargo xtask helper-cli upload <local> <remote>");
                return ExitCode::from(2);
            };
            let local = PathBuf::from(local);
            match client.upload(&local, &remote) {
                Ok(()) => {
                    eprintln!("[xtask] uploaded {} -> {}", local.display(), remote);
                    0
                }
                Err(e) => {
                    eprintln!("[xtask] upload: {e}");
                    1
                }
            }
        }
        "download" => {
            let (Some(remote), Some(local)) = (it.next(), it.next()) else {
                eprintln!("usage: cargo xtask helper-cli download <remote> <local>");
                return ExitCode::from(2);
            };
            let local = PathBuf::from(local);
            match client.download(&remote, &local) {
                Ok(()) => {
                    eprintln!("[xtask] downloaded {} -> {}", remote, local.display());
                    0
                }
                Err(e) => {
                    eprintln!("[xtask] download: {e}");
                    1
                }
            }
        }
        "list-claude-sessions" => {
            let Some(project) = it.next() else {
                eprintln!("usage: cargo xtask helper-cli list-claude-sessions <project-path>");
                return ExitCode::from(2);
            };
            match client.list_claude_sessions(&project) {
                Ok(metas) => {
                    for m in metas {
                        println!("{}\t{}", m.id, m.title);
                    }
                    0
                }
                Err(e) => {
                    eprintln!("[xtask] list: {e}");
                    1
                }
            }
        }
        other => {
            eprintln!("[xtask] unknown helper-cli subcommand: {other}");
            2
        }
    };
    let _ = client.shutdown();
    ExitCode::from(rc)
}

fn locate_local_helper() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "xtask binary has no parent dir".to_string())?;
    let candidate = dir.join(format!("muxdock-helper{}", std::env::consts::EXE_SUFFIX));
    if candidate.is_file() {
        return Ok(candidate);
    }
    Err(format!(
        "helper binary not found at {} — run `cargo build -p muxdock-helper` first",
        candidate.display()
    ))
}

fn bin_with_ext(bin: &str) -> String {
    bin.to_string()
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map_or_else(|| PathBuf::from("."), <Path as ToOwned>::to_owned)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        DYNAMIC_MSVC_RUNTIME_DLLS, PE_MACHINE_AMD64, PE_MACHINE_ARM64, PE_MAGIC_64,
        PE_SUBSYSTEM_WINDOWS_GUI, ReleaseBuildKind, ReleaseBuildRequest, STORE_ASSETS,
        UpdaterSigning, WINDOWS_10_SUPPORTED_OS_ID, WINDOWS_APP_ID, WindowsPeInfo,
        bump_patch_in_workspace, bump_patch_sources, installed_updater_signing,
        metadata_uses_version, microsoft_store_package_version, parse_release_build_args,
        render_store_asset, update_manifest, verify_windows_angle_runtime,
        verify_windows_binary_bytes, verify_windows_packaging_contract, windows_machine_for_target,
        wix_disables_launch_after_install, wix_has_windows_10_21h2_condition, workspace_root,
    };

    fn patch_release_fixture(label: &str, valid_member: bool) -> std::path::PathBuf {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "muxdock-patch-release-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n\n[workspace.package]\nversion = \"1.2.3\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(
            root.join("Packager.toml"),
            "name = \"fixture\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.lock"),
            "# This file is automatically @generated by Cargo.\nversion = 4\n\n[[package]]\nname = \"app\"\nversion = \"1.2.3\"\n",
        )
        .unwrap();
        if valid_member {
            fs::create_dir_all(root.join("app").join("src")).unwrap();
            fs::write(
                root.join("app").join("Cargo.toml"),
                "[package]\nname = \"app\"\nversion.workspace = true\nedition.workspace = true\n",
            )
            .unwrap();
            fs::write(root.join("app").join("src").join("lib.rs"), "").unwrap();
        }
        root
    }

    #[test]
    fn release_build_args_keep_update_disabled_modes_distinct_from_installed_artifacts() {
        assert_eq!(
            parse_release_build_args(&[]),
            Ok(ReleaseBuildRequest {
                target: None,
                kind: ReleaseBuildKind::Installed,
            })
        );
        assert_eq!(
            parse_release_build_args(&["--portable".to_owned()]),
            Ok(ReleaseBuildRequest {
                target: None,
                kind: ReleaseBuildKind::Portable,
            })
        );
        assert_eq!(
            parse_release_build_args(&["--store-msix".to_owned()]),
            Ok(ReleaseBuildRequest {
                target: None,
                kind: ReleaseBuildKind::StoreMsix,
            })
        );
        assert_eq!(
            parse_release_build_args(&["--target".to_owned(), "aarch64-apple-darwin".to_owned(),]),
            Ok(ReleaseBuildRequest {
                target: Some("aarch64-apple-darwin".to_owned()),
                kind: ReleaseBuildKind::Installed,
            })
        );
        assert!(
            parse_release_build_args(&[
                "--portable".to_owned(),
                "--target".to_owned(),
                "x86_64-pc-windows-msvc".to_owned(),
            ])
            .is_err()
        );
        assert!(
            parse_release_build_args(&[
                "--store-msix".to_owned(),
                "--target".to_owned(),
                "x86_64-pc-windows-msvc".to_owned(),
            ])
            .is_err()
        );
    }

    fn updater_signing_with(pairs: &[(&str, &str)]) -> Result<UpdaterSigning, String> {
        installed_updater_signing(&|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn detached_updater_signing_embeds_the_public_key_and_refuses_the_private_key() {
        const ENDPOINT: (&str, &str) = (
            "MUXDOCK_UPDATE_ENDPOINT",
            "https://updates.example/{{channel}}/latest.json",
        );
        const PUBKEY: (&str, &str) = ("MUXDOCK_UPDATE_PUBKEY", "cHVibGlj");
        const KEY: (&str, &str) = ("CARGO_PACKAGER_SIGN_PRIVATE_KEY", "c2VjcmV0");
        const PASSWORD: (&str, &str) = ("CARGO_PACKAGER_SIGN_PRIVATE_KEY_PASSWORD", "pw");
        const DETACHED: (&str, &str) = ("MUXDOCK_DETACHED_UPDATER_SIGNING", "1");

        assert_eq!(
            updater_signing_with(&[ENDPOINT, PUBKEY, KEY, PASSWORD]),
            Ok(UpdaterSigning::Inline)
        );
        let missing_key = updater_signing_with(&[ENDPOINT, PUBKEY]).unwrap_err();
        assert!(missing_key.contains("CARGO_PACKAGER_SIGN_PRIVATE_KEY"));

        assert_eq!(
            updater_signing_with(&[ENDPOINT, PUBKEY, DETACHED]),
            Ok(UpdaterSigning::Detached)
        );
        // An unset CI secret expands to an empty value; it holds no key.
        assert_eq!(
            updater_signing_with(&[ENDPOINT, PUBKEY, DETACHED, (KEY.0, "")]),
            Ok(UpdaterSigning::Detached)
        );
        for leaked in [KEY, PASSWORD] {
            let error = updater_signing_with(&[ENDPOINT, PUBKEY, DETACHED, leaked]).unwrap_err();
            assert!(error.contains(leaked.0), "{error}");
        }
        let no_pubkey = updater_signing_with(&[ENDPOINT, DETACHED]).unwrap_err();
        assert!(no_pubkey.contains("MUXDOCK_UPDATE_PUBKEY"));
        assert!(
            updater_signing_with(&[
                ENDPOINT,
                PUBKEY,
                ("MUXDOCK_DETACHED_UPDATER_SIGNING", "true")
            ])
            .is_err()
        );
    }

    #[test]
    fn store_package_version_offsets_semver_major_and_reserves_revision() {
        let version = semver::Version::parse("0.1.2").unwrap();
        assert_eq!(
            microsoft_store_package_version(&version),
            Ok("1.1.2.0".to_owned())
        );
        let stable = semver::Version::parse("1.0.0").unwrap();
        assert_eq!(
            microsoft_store_package_version(&stable),
            Ok("2.0.0.0".to_owned())
        );
        let prerelease = semver::Version::parse("1.0.0-beta.1").unwrap();
        assert!(microsoft_store_package_version(&prerelease).is_err());
        let overflow = semver::Version::parse("65535.0.0").unwrap();
        assert!(microsoft_store_package_version(&overflow).is_err());
    }

    #[test]
    fn store_assets_render_to_the_declared_png_dimensions() {
        let source = std::fs::read(workspace_root().join("assets").join("app-icon.svg")).unwrap();
        let tree = resvg::usvg::Tree::from_data(&source, &resvg::usvg::Options::default()).unwrap();
        for &(_, size) in STORE_ASSETS {
            let png = render_store_asset(&tree, size).unwrap();
            assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(
                u32::from_be_bytes(png[16..20].try_into().unwrap()),
                u32::from(size)
            );
            assert_eq!(
                u32::from_be_bytes(png[20..24].try_into().unwrap()),
                u32::from(size)
            );
        }
    }

    #[test]
    fn patch_release_advances_both_manifests_and_preserves_other_content() {
        let cargo = r#"[workspace]
members = ["crates/*"]

[workspace.package]
# Public desktop version.
version = "0.1.9"
edition = "2024"
"#;
        let packager = r#"name = "muxdock"
version = "0.1.9"
identifier = "com.muxdock.app"
"#;
        let (cargo, packager, next) = bump_patch_sources(cargo, packager).unwrap();
        assert_eq!(next.to_string(), "0.1.10");
        assert!(cargo.contains("# Public desktop version."));
        assert!(cargo.contains("version = \"0.1.10\""));
        assert!(cargo.contains("edition = \"2024\""));
        assert!(packager.contains("version = \"0.1.10\""));
        assert!(packager.contains("identifier = \"com.muxdock.app\""));
    }

    #[test]
    fn patch_release_rejects_manifest_drift_and_non_plain_versions() {
        let cargo = "[workspace.package]\nversion = \"1.2.3\"\n";
        let mismatched = "version = \"1.2.4\"\n";
        assert!(bump_patch_sources(cargo, mismatched).is_err());

        let prerelease = "[workspace.package]\nversion = \"1.2.3-rc.1\"\n";
        let packager = "version = \"1.2.3-rc.1\"\n";
        assert!(bump_patch_sources(prerelease, packager).is_err());
    }

    #[test]
    fn release_metadata_requires_every_workspace_package_on_the_new_version() {
        let valid = br#"{"packages":[{"id":"path+file:///muxdock#0.1.1","name":"muxdock","version":"0.1.1"},{"id":"path+file:///xtask#0.1.1","name":"xtask","version":"0.1.1"},{"id":"registry+dep#9.9.9","name":"dep","version":"9.9.9"}],"workspace_members":["path+file:///muxdock#0.1.1","path+file:///xtask#0.1.1"]}"#;
        let expected = semver::Version::new(0, 1, 1);
        assert_eq!(metadata_uses_version(valid, &expected), Ok(()));

        let stale = br#"{"packages":[{"id":"path+file:///muxdock#0.1.0","name":"muxdock","version":"0.1.0"}],"workspace_members":["path+file:///muxdock#0.1.0"]}"#;
        assert!(metadata_uses_version(stale, &expected).is_err());
    }

    #[test]
    fn patch_release_updates_real_manifests_and_lockfile() {
        let root = patch_release_fixture("success", true);
        let result = bump_patch_in_workspace(&root);
        assert_eq!(result, Ok(semver::Version::new(1, 2, 4)));
        assert!(
            std::fs::read_to_string(root.join("Cargo.toml"))
                .unwrap()
                .contains("version = \"1.2.4\"")
        );
        assert!(
            std::fs::read_to_string(root.join("Packager.toml"))
                .unwrap()
                .contains("version = \"1.2.4\"")
        );
        assert!(
            std::fs::read_to_string(root.join("Cargo.lock"))
                .unwrap()
                .contains("version = \"1.2.4\"")
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn patch_release_restores_all_files_when_metadata_fails() {
        let root = patch_release_fixture("rollback", false);
        let original_cargo = std::fs::read(root.join("Cargo.toml")).unwrap();
        let original_packager = std::fs::read(root.join("Packager.toml")).unwrap();
        let original_lock = std::fs::read(root.join("Cargo.lock")).unwrap();
        assert!(bump_patch_in_workspace(&root).is_err());
        assert_eq!(
            std::fs::read(root.join("Cargo.toml")).unwrap(),
            original_cargo
        );
        assert_eq!(
            std::fs::read(root.join("Packager.toml")).unwrap(),
            original_packager
        );
        assert_eq!(
            std::fs::read(root.join("Cargo.lock")).unwrap(),
            original_lock
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn signed_update_manifest_uses_the_runtime_platform_keys() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "muxdock-update-manifest-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&root).unwrap();
        let windows = root.join("MuxDock-windows.msi");
        let mac_x64 = root.join("MuxDock-macos-x86_64.app.tar.gz");
        let mac_arm64 = root.join("MuxDock-macos-aarch64.app.tar.gz");
        for (artifact, signature) in [
            (&windows, "windows-signature"),
            (&mac_x64, "intel-signature"),
            (&mac_arm64, "arm-signature"),
        ] {
            fs::write(artifact, b"signed artifact fixture").unwrap();
            fs::write(format!("{}.sig", artifact.display()), signature).unwrap();
        }
        let output = root.join("latest.json");
        let base_url = format!(
            "https://www.muxdock.com/releases/v{}/",
            env!("CARGO_PKG_VERSION")
        );
        let args = vec![
            base_url.clone(),
            output.display().to_string(),
            windows.display().to_string(),
            mac_x64.display().to_string(),
            mac_arm64.display().to_string(),
        ];
        assert!(update_manifest(&args));

        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
        let platforms = manifest["platforms"].as_object().unwrap();
        assert_eq!(platforms.len(), 3);
        assert_eq!(platforms["windows-x86_64"]["format"], "wix");
        assert_eq!(platforms["macos-x86_64"]["format"], "app");
        assert_eq!(platforms["macos-aarch64"]["format"], "app");
        assert_eq!(
            platforms["macos-aarch64"]["url"],
            format!("{base_url}MuxDock-macos-aarch64.app.tar.gz")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn windows_angle_runtime_bundle_matches_pinned_hashes() {
        let runtime = workspace_root()
            .join("packaging")
            .join("windows")
            .join("angle")
            .join("x64");
        assert!(verify_windows_angle_runtime(&runtime));
    }

    #[test]
    fn windows_packager_contract_carries_angle_beside_the_executable() {
        assert!(verify_windows_packaging_contract());
    }

    fn windows_pe_fixture(os_major: u16, subsystem_major: u16) -> Vec<u8> {
        let pe_offset = 0x80_usize;
        let coff_offset = pe_offset + 4;
        let optional_offset = coff_offset + 20;
        let mut bytes = vec![0_u8; 0x300];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[0x3C..0x40].copy_from_slice(&0x80_u32.to_le_bytes());
        bytes[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
        bytes[coff_offset..coff_offset + 2].copy_from_slice(&PE_MACHINE_AMD64.to_le_bytes());
        bytes[coff_offset + 16..coff_offset + 18].copy_from_slice(&240_u16.to_le_bytes());
        bytes[optional_offset..optional_offset + 2].copy_from_slice(&PE_MAGIC_64.to_le_bytes());
        bytes[optional_offset + 40..optional_offset + 42].copy_from_slice(&os_major.to_le_bytes());
        bytes[optional_offset + 48..optional_offset + 50]
            .copy_from_slice(&subsystem_major.to_le_bytes());
        bytes[optional_offset + 68..optional_offset + 70]
            .copy_from_slice(&PE_SUBSYSTEM_WINDOWS_GUI.to_le_bytes());
        let manifest_offset = 0x180;
        bytes[manifest_offset..manifest_offset + WINDOWS_10_SUPPORTED_OS_ID.len()]
            .copy_from_slice(WINDOWS_10_SUPPORTED_OS_ID.as_bytes());
        let app_offset = 0x1D0;
        bytes[app_offset..app_offset + WINDOWS_APP_ID.len()]
            .copy_from_slice(WINDOWS_APP_ID.as_bytes());
        bytes
    }

    #[test]
    fn windows_release_pe_requires_win10_loader_and_manifest_contract() {
        let bytes = windows_pe_fixture(10, 10);
        assert_eq!(
            verify_windows_binary_bytes(&bytes, PE_MACHINE_AMD64),
            Ok(WindowsPeInfo {
                machine: PE_MACHINE_AMD64,
                operating_system_version: (10, 0),
                subsystem_version: (10, 0),
                subsystem: PE_SUBSYSTEM_WINDOWS_GUI,
            })
        );
    }

    #[test]
    fn windows_release_pe_rejects_an_unpinned_subsystem() {
        let bytes = windows_pe_fixture(6, 6);
        assert_eq!(
            verify_windows_binary_bytes(&bytes, PE_MACHINE_AMD64),
            Err("PE operating-system version is 6.0, expected 10.0".to_owned())
        );
    }

    #[test]
    fn windows_release_pe_rejects_dynamic_msvc_runtime() {
        let mut bytes = windows_pe_fixture(10, 10);
        bytes.extend_from_slice(DYNAMIC_MSVC_RUNTIME_DLLS[0]);
        assert_eq!(
            verify_windows_binary_bytes(&bytes, PE_MACHINE_AMD64),
            Err(
                "binary dynamically imports vcruntime140.dll instead of using the static MSVC runtime"
                    .to_owned()
            )
        );
    }

    #[test]
    fn windows_release_pe_must_match_the_requested_architecture() {
        let bytes = windows_pe_fixture(10, 10);
        assert_eq!(
            verify_windows_binary_bytes(&bytes, PE_MACHINE_ARM64),
            Err("PE machine is 0x8664, expected 0xAA64".to_owned())
        );
    }

    #[test]
    fn windows_release_target_selects_the_matching_pe_machine() {
        assert_eq!(
            windows_machine_for_target(Some("x86_64-pc-windows-msvc")),
            Some(PE_MACHINE_AMD64)
        );
        assert_eq!(
            windows_machine_for_target(Some("aarch64-pc-windows-msvc")),
            Some(PE_MACHINE_ARM64)
        );
        assert_eq!(
            windows_machine_for_target(Some("i686-pc-windows-msvc")),
            None
        );
    }

    #[test]
    fn wix_contract_uses_the_real_win10_21h2_registry_build() {
        let valid = r#"
            <Wix>
              <Fragment>
                <Property Id="MUXDOCK_WINDOWS_BUILD" Secure="yes">
                  <RegistrySearch Id="MuxDockWindowsBuild"
                                  Root="HKLM"
                                  Key="SOFTWARE\Microsoft\Windows NT\CurrentVersion"
                                  Name="CurrentBuildNumber"
                                  Type="raw"
                                  Win64="yes" />
                </Property>
                <Condition>
                  Installed OR (VersionNT64 AND MUXDOCK_WINDOWS_BUILD &gt;= 19044)
                </Condition>
              </Fragment>
            </Wix>
        "#;
        assert!(wix_has_windows_10_21h2_condition(valid));
        assert!(!wix_has_windows_10_21h2_condition(&valid.replace(
            "VersionNT64 AND MUXDOCK_WINDOWS_BUILD &gt;= 19044",
            "VersionNT64 &gt;= 1000 AND WindowsBuild &gt;= 19044"
        )));
        assert!(!wix_has_windows_10_21h2_condition(
            &valid.replace(" Secure=\"yes\"", "")
        ));
        assert!(!wix_has_windows_10_21h2_condition(
            &valid.replace("CurrentBuildNumber", "CurrentVersion")
        ));
    }

    #[test]
    fn wix_contract_keeps_windows_installer_from_launching_muxdock() {
        let valid = r#"
            <Wix>
              <Fragment>
                <CustomAction Id="MuxDockHideLaunchCheckbox"
                              Property="WIXUI_EXITDIALOGOPTIONALCHECKBOXTEXT"
                              Value="[MUXDOCK_UNSET_PROPERTY]" />
                <CustomAction Id="MuxDockSkipLaunchOnFinish"
                              Property="WIXUI_EXITDIALOGOPTIONALCHECKBOX"
                              Value="0" />
                <InstallUISequence>
                  <Custom Action="MuxDockHideLaunchCheckbox" After="CostFinalize" />
                  <Custom Action="MuxDockSkipLaunchOnFinish" After="MuxDockHideLaunchCheckbox" />
                </InstallUISequence>
              </Fragment>
            </Wix>
        "#;
        assert!(wix_disables_launch_after_install(valid));
        // Scheduled only for the server-side sequence: the exit dialog never sees it.
        assert!(!wix_disables_launch_after_install(
            &valid.replace("InstallUISequence>", "InstallExecuteSequence>")
        ));
        // Hidden but still launching on Finish, or vice versa.
        assert!(!wix_disables_launch_after_install(
            &valid.replace("Value=\"0\"", "Value=\"1\"")
        ));
        assert!(!wix_disables_launch_after_install(&valid.replace(
            "<Custom Action=\"MuxDockHideLaunchCheckbox\" After=\"CostFinalize\" />",
            ""
        )));
        assert!(!wix_disables_launch_after_install(&valid.replace(
            "After=\"MuxDockHideLaunchCheckbox\" />",
            "After=\"MuxDockHideLaunchCheckbox\">NOT Installed</Custom>"
        )));
        assert!(wix_disables_launch_after_install(include_str!(
            "../../Packager.toml"
        )));
    }
}
