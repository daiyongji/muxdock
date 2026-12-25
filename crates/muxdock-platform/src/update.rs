//! Signed online-update discovery and installation.
//!
//! Official builds inject the endpoint template and updater public key at
//! compile time. Developer builds without either value stay inert.

use std::cell::Cell;
use std::fmt;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cargo_packager_updater::{
    Config, Update, UpdateFormat, UpdaterBuilder, semver::Version, url::Url,
};
use muxdock_core::update::{DownloadProgress, UpdateChannel, UpdateInfo};

const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(10);

/// A verified artifact kept for a later run is `muxdock-<version>.update` in
/// [`kept_dir`] (ADR-0296).
const KEPT_PREFIX: &str = "muxdock-";
const KEPT_SUFFIX: &str = ".update";
/// Prefix of a kept artifact still being written; it lands by rename.
const PARTIAL_PREFIX: &str = ".partial-";
/// A partial write older than this was left by a run that ended mid-write.
const STALE_PARTIAL_AGE: Duration = Duration::from_hours(1);

#[derive(Clone, Copy)]
struct CandidateIdentity<'a> {
    version: &'a str,
    url: &'a Url,
    signature: &'a str,
    format: UpdateFormat,
}

impl<'a> From<&'a Update> for CandidateIdentity<'a> {
    fn from(update: &'a Update) -> Self {
        Self {
            version: &update.version,
            url: &update.download_url,
            signature: &update.signature,
            format: update.format,
        }
    }
}

/// A downloaded and signature-verified updater artifact.
///
/// The opaque value deliberately keeps third-party updater details and the
/// cache handle inside `muxdock-platform`. Clones share one anonymous temporary
/// artifact; the operating system deletes it when the last handle closes.
#[derive(Clone)]
pub struct PreparedUpdate {
    candidate: Update,
    artifact: Arc<PreparedArtifact>,
    info: UpdateInfo,
}

struct PreparedArtifact {
    file: Mutex<fs::File>,
    len: u64,
}

impl fmt::Debug for PreparedUpdate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedUpdate")
            .field("version", &self.info.version)
            .field("artifact_bytes", &self.artifact.len)
            .finish_non_exhaustive()
    }
}

impl PreparedUpdate {
    #[must_use]
    pub fn info(&self) -> &UpdateInfo {
        &self.info
    }
}

/// Whether this binary contains a usable release endpoint and public key.
#[must_use]
pub fn is_configured() -> bool {
    compile_time_config().is_some()
}

/// Whether installation and updates for this build are owned by Microsoft
/// Store instead of MuxDock's direct-download updater.
#[must_use]
pub fn is_microsoft_store_managed() -> bool {
    option_env!("MUXDOCK_DISTRIBUTION") == Some("microsoft-store")
}

/// Check the selected release channel for a newer signed-update candidate.
///
/// A kept artifact of any other version is deleted: once the channel names
/// a different release, or none newer than this build, it will not be used.
pub fn check(channel: UpdateChannel) -> Result<Option<UpdateInfo>, String> {
    let candidate = check_latest(channel)?;
    let keep = candidate
        .as_ref()
        .and_then(|update| kept_file_name(&update.version));
    forget_kept_except(&kept_dir(), keep.as_deref());
    Ok(candidate.map(|update| update_info(&update)))
}

/// Re-check, download, and signature-verify exactly the version the user
/// reviewed while the application and its PTY sessions are still running.
///
/// The returned artifact is ready for [`confirm`] and [`install`] without any
/// further download after the user's sessions have been closed.
///
/// An artifact an earlier run downloaded for this version is used instead of
/// a download when it still verifies against the candidate's signature and
/// the embedded key; a fresh download is kept for later runs (ADR-0296).
///
/// `on_progress` runs on the calling thread, at most once per
/// [`DownloadProgress::report_step`] change plus once when the transfer
/// finishes, so it is cheap enough to forward each call to the UI.
pub fn prepare(
    channel: UpdateChannel,
    expected_version: &str,
    on_progress: impl Fn(DownloadProgress),
) -> Result<PreparedUpdate, String> {
    let mut candidate = reviewed_candidate(channel, expected_version)?;
    let kept = kept_dir();
    let bytes = if let Some(bytes) = load_kept(
        &kept,
        &candidate.version,
        &candidate.signature,
        &candidate.config.pubkey,
    ) {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        on_progress(DownloadProgress {
            received: len,
            total: Some(len),
        });
        bytes
    } else {
        // The manifest is tiny and gets a short timeout. Release bundles can
        // be much larger, so give the verified download its own bounded
        // window.
        candidate.timeout = Some(DOWNLOAD_TIMEOUT);
        let bytes = download_verified(&candidate, expected_version, on_progress)?;
        keep_verified(&kept, &candidate.version, &bytes);
        bytes
    };
    let artifact = stage_verified_artifact(&bytes)?;
    let info = update_info(&candidate);
    Ok(PreparedUpdate {
        candidate,
        artifact,
        info,
    })
}

/// Download `candidate` and check its signature (inside the updater crate).
fn download_verified(
    candidate: &Update,
    expected_version: &str,
    on_progress: impl Fn(DownloadProgress),
) -> Result<Vec<u8>, String> {
    let progress = Cell::new(DownloadProgress::default());
    let reported_step = Cell::new(None);
    candidate
        .download_extended(
            |chunk, total| {
                let previous = progress.get();
                let next = DownloadProgress {
                    received: previous.received.saturating_add(chunk as u64),
                    total,
                };
                progress.set(next);
                let step = next.report_step();
                if reported_step.get() != Some(step) {
                    reported_step.set(Some(step));
                    on_progress(next);
                }
            },
            || {
                // A server without Content-Length never reaches 100%; report
                // the final size so the bar shows the transfer as finished.
                let received = progress.get().received;
                on_progress(DownloadProgress {
                    received,
                    total: Some(received),
                });
            },
        )
        .map_err(|error| format!("Failed to download update {expected_version}: {error}"))
}

/// Why [`confirm`] refused a prepared update.
#[derive(Debug, Clone)]
pub enum ConfirmError {
    /// The channel now names another artifact: a newer release, or the same
    /// version re-signed. Prepare this one instead (ADR-0297).
    Superseded(UpdateInfo),
    /// The release was withdrawn or the channel could not be read.
    Failed(String),
}

/// Confirm that the promoted channel still names the exact signed artifact
/// that was prepared. This check runs immediately before graceful shutdown, so
/// a withdrawn or replaced candidate never closes the user's live sessions.
pub fn confirm(
    channel: UpdateChannel,
    prepared: PreparedUpdate,
) -> Result<PreparedUpdate, ConfirmError> {
    let current = check_latest(channel)
        .map_err(ConfirmError::Failed)?
        .ok_or_else(|| {
            ConfirmError::Failed("The selected update is no longer available.".to_owned())
        })?;
    if !same_candidate_identity(&prepared.candidate, &current) {
        return Err(ConfirmError::Superseded(update_info(&current)));
    }
    Ok(prepared)
}

/// Install an already downloaded and signature-verified artifact.
///
/// On Windows MuxDock runs the MSI itself ([`install_windows_msi`]) and
/// terminates this process; on macOS this function can return after replacing
/// the app bundle, so the caller remains responsible for exiting.
pub fn install(prepared: &PreparedUpdate) -> Result<(), String> {
    let version = prepared.info.version.clone();
    let bytes = read_prepared_artifact(&prepared.artifact)?;
    #[cfg(windows)]
    if matches!(prepared.candidate.format, UpdateFormat::Wix) {
        return install_windows_msi(&bytes)
            .map_err(|error| format!("Failed to install update {version}: {error}"));
    }
    prepared
        .candidate
        .install(bytes)
        .map_err(|error| format!("Failed to install update {version}: {error}"))
}

/// `msiexec` mode for updates: the upstream updater's default (`/passive`,
/// progress bar only) plus the restart prompt it always adds.
#[cfg(any(windows, test))]
const WINDOWS_MSIEXEC_MODE: [&str; 2] = ["/passive", "/promptrestart"];

/// Run a verified MSI update, then restart MuxDock through the desktop shell.
///
/// cargo-packager-updater would restart MuxDock with `Start-Process <exe>`
/// from a PowerShell child of this process. Windows Installer enables
/// redirection-trust enforcement on itself, and that policy is inherited by
/// child processes, so a MuxDock started by the installer (or by a MuxDock
/// that was) cannot traverse junctions created by ordinary users (OS error
/// 448) in any of its terminals. The restart chain would then carry the
/// policy into every later version. `explorer.exe <exe>` hands the launch to
/// the running shell, so the new MuxDock starts without it.
#[cfg(windows)]
fn install_windows_msi(bytes: &[u8]) -> Result<(), String> {
    use std::process::Command;

    let mut msi = tempfile::Builder::new()
        .prefix("muxdock-update-")
        .suffix(".msi")
        .tempfile()
        .map_err(|error| format!("cannot create the installer file: {error}"))?;
    msi.write_all(bytes)
        .map_err(|error| format!("cannot write the installer file: {error}"))?;
    let (file, msi_path) = msi
        .keep()
        .map_err(|error| format!("cannot keep the installer file: {error}"))?;
    drop(file);
    let exe = std::env::current_exe()
        .map_err(|error| format!("cannot locate the MuxDock executable: {error}"))?;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let script = windows_msi_install_script(&system_root, &msi_path, &exe)?;

    let mut installer = Command::new(format!(
        r"{system_root}\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    installer
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-EncodedCommand",
        ])
        .arg(powershell_encoded_command(&script));
    crate::configure_background_command(&mut installer);
    if installer.spawn().is_err() {
        // Same fallback as the upstream updater: install without a restart.
        Command::new(format!(r"{system_root}\System32\msiexec.exe"))
            .arg("/i")
            .arg(&msi_path)
            .args(WINDOWS_MSIEXEC_MODE)
            .spawn()
            .map_err(|error| format!("cannot start Windows Installer: {error}"))?;
    }
    // msiexec must be able to replace this executable.
    std::process::exit(0);
}

/// PowerShell that installs `msi` and then restarts `exe` via Explorer. The
/// restart sits in `finally`, so a failed or cancelled install still brings
/// MuxDock back.
#[cfg(any(windows, test))]
fn windows_msi_install_script(system_root: &str, msi: &Path, exe: &Path) -> Result<String, String> {
    let quote = |path: &Path| {
        path.to_str()
            .map(powershell_single_quoted)
            .ok_or_else(|| format!("path is not valid Unicode: {}", path.display()))
    };
    let msiexec = powershell_single_quoted(&format!(r"{system_root}\System32\msiexec.exe"));
    let explorer = powershell_single_quoted(&format!(r"{system_root}\explorer.exe"));
    let msi = quote(msi)?;
    let exe = quote(exe)?;
    let mode = WINDOWS_MSIEXEC_MODE
        .iter()
        .map(|arg| powershell_single_quoted(arg))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!(
        "$ErrorActionPreference = 'Stop'\n\
         try {{\n\
         \x20   Start-Process -Wait -FilePath {msiexec} -ArgumentList @('/i', ('\"' + {msi} + '\"'), {mode})\n\
         }} finally {{\n\
         \x20   Start-Process -FilePath {explorer} -ArgumentList @('\"' + {exe} + '\"')\n\
         }}\n"
    ))
}

/// A PowerShell single-quoted literal. PowerShell also ends such literals at
/// the typographic quotes U+2018..U+201B, so those are doubled as well.
#[cfg(any(windows, test))]
fn powershell_single_quoted(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(ch);
        }
        quoted.push(ch);
    }
    quoted.push('\'');
    quoted
}

/// `-EncodedCommand` payload: Base64 of the UTF-16LE script. It sidesteps
/// Windows PowerShell's command-line quoting rules for paths with spaces.
#[cfg(any(windows, test))]
fn powershell_encoded_command(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64_standard(&bytes)
}

#[cfg(any(windows, test))]
fn base64_standard(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = chunk.iter().enumerate().fold(0u32, |acc, (index, &byte)| {
            acc | (u32::from(byte) << (16 - 8 * index))
        });
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet = (triple >> (18 - 6 * index)) & 0x3f;
                encoded.push(char::from(ALPHABET[sextet as usize]));
            } else {
                encoded.push('=');
            }
        }
    }
    encoded
}

fn reviewed_candidate(channel: UpdateChannel, expected_version: &str) -> Result<Update, String> {
    let update = check_latest(channel)?
        .ok_or_else(|| "The selected update is no longer available.".to_owned())?;
    if update.version != expected_version {
        return Err(format!(
            "The available release changed from {expected_version} to {}; check again before installing.",
            update.version
        ));
    }
    Ok(update)
}

fn same_candidate_identity(prepared: &Update, current: &Update) -> bool {
    candidate_identity_matches(prepared.into(), current.into())
}

fn candidate_identity_matches(
    prepared: CandidateIdentity<'_>,
    current: CandidateIdentity<'_>,
) -> bool {
    prepared.version == current.version
        && prepared.url == current.url
        && prepared.signature == current.signature
        && std::mem::discriminant(&prepared.format) == std::mem::discriminant(&current.format)
}

fn update_cache_root() -> PathBuf {
    super::paths::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("updates")
}

/// Where verified artifacts wait for a later run (ADR-0296).
fn kept_dir() -> PathBuf {
    update_cache_root().join("downloaded")
}

/// File name of the kept artifact for `version`, or `None` for a version
/// that is not a plain release string (it is then never kept).
fn kept_file_name(version: &str) -> Option<String> {
    let plain = !version.is_empty()
        && version.len() <= 64
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'));
    plain.then(|| format!("{KEPT_PREFIX}{version}{KEPT_SUFFIX}"))
}

/// The artifact an earlier run kept for `version`, if it still carries
/// `signature` under `pubkey`. One that does not (a re-signed release, a
/// damaged or replaced file) is deleted.
fn load_kept(dir: &Path, version: &str, signature: &str, pubkey: &str) -> Option<Vec<u8>> {
    let path = dir.join(kept_file_name(version)?);
    let bytes = fs::read(&path).ok()?;
    if signature_verifies(&bytes, signature, pubkey) {
        Some(bytes)
    } else {
        let _ = fs::remove_file(&path);
        None
    }
}

/// Keep verified bytes for later runs and delete every other version. Best
/// effort: when it fails, the next run downloads again.
fn keep_verified(dir: &Path, version: &str, bytes: &[u8]) {
    let Some(name) = kept_file_name(version) else {
        return;
    };
    let write = || -> std::io::Result<()> {
        fs::create_dir_all(dir)?;
        let mut partial = tempfile::Builder::new()
            .prefix(PARTIAL_PREFIX)
            .tempfile_in(dir)?;
        partial.write_all(bytes)?;
        partial.as_file().sync_all()?;
        partial
            .persist(dir.join(&name))
            .map_err(|error| error.error)?;
        Ok(())
    };
    let _ = write();
    forget_kept_except(dir, Some(&name));
}

/// Delete kept artifacts other than the file named `keep`, and partial writes
/// a run left when it ended mid-write.
fn forget_kept_except(dir: &Path, keep: Option<&str>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let other_version =
            name.starts_with(KEPT_PREFIX) && name.ends_with(KEPT_SUFFIX) && Some(name) != keep;
        let stale_partial = name.starts_with(PARTIAL_PREFIX)
            && entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age > STALE_PARTIAL_AGE);
        if other_version || stale_partial {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `bytes` carry `signature` (the manifest's base64 of a minisign
/// signature file) under `pubkey` (base64 of a minisign public key file): the
/// check cargo-packager-updater makes after a download, legacy signatures
/// included.
fn signature_verifies(bytes: &[u8], signature: &str, pubkey: &str) -> bool {
    let text = |base64: &str| base64_decode(base64).and_then(|bytes| String::from_utf8(bytes).ok());
    let (Some(pubkey), Some(signature)) = (text(pubkey), text(signature)) else {
        return false;
    };
    let (Ok(pubkey), Ok(signature)) = (
        minisign_verify::PublicKey::decode(&pubkey),
        minisign_verify::Signature::decode(&signature),
    ) else {
        return false;
    };
    pubkey.verify(bytes, &signature, true).is_ok()
}

/// Standard padded base64, rejecting anything else (as the updater's decoder
/// does).
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn sextet(symbol: u8) -> Option<u32> {
        let value = match symbol {
            b'A'..=b'Z' => symbol - b'A',
            b'a'..=b'z' => symbol - b'a' + 26,
            b'0'..=b'9' => symbol - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        Some(u32::from(value))
    }
    let (quads, rest) = text.as_bytes().as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let last = quads.len().saturating_sub(1);
    let mut decoded = Vec::with_capacity(quads.len() * 3);
    for (index, quad) in quads.iter().enumerate() {
        let padding = quad
            .iter()
            .rev()
            .take_while(|&&symbol| symbol == b'=')
            .count();
        if padding > 2 || (padding > 0 && index != last) {
            return None;
        }
        let mut triple = 0u32;
        for (position, &symbol) in quad.iter().enumerate() {
            let value = if position < 4 - padding {
                sextet(symbol)?
            } else {
                0
            };
            triple = (triple << 6) | value;
        }
        let [_, first, second, third] = triple.to_be_bytes();
        decoded.extend_from_slice(&[first, second, third][..3 - padding]);
    }
    Some(decoded)
}

fn stage_verified_artifact(bytes: &[u8]) -> Result<Arc<PreparedArtifact>, String> {
    stage_verified_artifact_in(&update_cache_root(), bytes)
}

fn stage_verified_artifact_in(root: &Path, bytes: &[u8]) -> Result<Arc<PreparedArtifact>, String> {
    fs::create_dir_all(root).map_err(|error| format!("Failed to create update cache: {error}"))?;
    // Keep an anonymous temporary file handle instead of a pathname. On
    // Windows `tempfile_in` uses delete-on-close; on Unix the file is unlinked
    // immediately. The OS therefore reclaims it even if the platform updater
    // terminates this process without running Rust destructors.
    let mut file = tempfile::tempfile_in(root)
        .map_err(|error| format!("Failed to create prepared update: {error}"))?;
    file.write_all(bytes)
        .map_err(|error| format!("Failed to cache prepared update: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("Failed to flush prepared update: {error}"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("Failed to rewind prepared update: {error}"))?;
    let len = u64::try_from(bytes.len())
        .map_err(|_| "Prepared update is too large for this platform.".to_owned())?;
    Ok(Arc::new(PreparedArtifact {
        file: Mutex::new(file),
        len,
    }))
}

fn read_prepared_artifact(artifact: &PreparedArtifact) -> Result<Vec<u8>, String> {
    let mut file = artifact
        .file
        .lock()
        .map_err(|_| "The prepared update cache lock was poisoned.".to_owned())?;
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("Failed to rewind prepared update: {error}"))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| format!("Failed to read prepared update: {error}"))?;
    drop(file);
    let actual_len = u64::try_from(bytes.len())
        .map_err(|_| "Prepared update is too large for this platform.".to_owned())?;
    if actual_len != artifact.len {
        return Err("The prepared update cache was truncated.".to_owned());
    }
    Ok(bytes)
}

fn check_latest(channel: UpdateChannel) -> Result<Option<Update>, String> {
    let (endpoint_template, pubkey) = compile_time_config().ok_or_else(|| {
        "Online updates are unavailable in this build (release endpoint or public key missing)."
            .to_owned()
    })?;
    let endpoint = endpoint_for_channel(endpoint_template, channel)?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|error| format!("Invalid application version: {error}"))?;
    let config = Config {
        endpoints: vec![endpoint],
        pubkey: pubkey.to_owned(),
        ..Config::default()
    };
    UpdaterBuilder::new(current, config)
        .timeout(CHECK_TIMEOUT)
        .build()
        .and_then(|updater| updater.check())
        .map_err(|error| format!("Update check failed: {error}"))
}

fn update_info(update: &Update) -> UpdateInfo {
    UpdateInfo {
        version: update.version.clone(),
        notes: update.body.clone(),
        published_at: update.date.map(|date| date.to_string()),
    }
}

fn compile_time_config() -> Option<(&'static str, &'static str)> {
    let endpoint = option_env!("MUXDOCK_UPDATE_ENDPOINT")?.trim();
    let pubkey = option_env!("MUXDOCK_UPDATE_PUBKEY")?.trim();
    (!endpoint.is_empty() && !pubkey.is_empty()).then_some((endpoint, pubkey))
}

fn endpoint_for_channel(template: &str, channel: UpdateChannel) -> Result<Url, String> {
    let endpoint = template.replace("{{channel}}", channel.as_str());
    Url::parse(&endpoint).map_err(|error| format!("Invalid update endpoint: {error}"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// The restart must go through Explorer, never `Start-Process <exe>`
    /// from this process tree: Windows Installer's inherited
    /// redirection-trust enforcement would otherwise follow MuxDock into
    /// every terminal (junctions fail with OS error 448).
    #[test]
    fn msi_update_restarts_muxdock_through_the_desktop_shell() {
        let exe = r"C:\Program Files\MuxDock\muxdock.exe";
        let script = windows_msi_install_script(
            r"C:\Windows",
            Path::new(r"C:\Users\me\AppData\Local\Temp\muxdock-update-1.msi"),
            Path::new(exe),
        )
        .unwrap();
        assert!(script.contains(
            r#"Start-Process -Wait -FilePath 'C:\Windows\System32\msiexec.exe' -ArgumentList @('/i', ('"' + 'C:\Users\me\AppData\Local\Temp\muxdock-update-1.msi' + '"'), '/passive', '/promptrestart')"#
        ));
        assert!(script.contains(
            r#"Start-Process -FilePath 'C:\Windows\explorer.exe' -ArgumentList @('"' + 'C:\Program Files\MuxDock\muxdock.exe' + '"')"#
        ));
        assert_eq!(script.matches(exe).count(), 1, "{script}");
        let finally = script.find("} finally {").unwrap();
        assert!(script.find("explorer.exe").unwrap() > finally);
        assert!(script.find("msiexec.exe").unwrap() < finally);
    }

    #[test]
    fn powershell_literals_double_every_single_quote_form() {
        assert_eq!(
            powershell_single_quoted("C:\\O'Neil\u{2019}s dir"),
            "'C:\\O''Neil\u{2019}\u{2019}s dir'"
        );
        let script = windows_msi_install_script(
            r"C:\Windows",
            Path::new(r"C:\Users\O'Neil\update.msi"),
            Path::new(r"D:\Apps\Mux Dock\muxdock.exe"),
        )
        .unwrap();
        assert!(script.contains(r"'C:\Users\O''Neil\update.msi'"));
        assert!(script.contains(r"'D:\Apps\Mux Dock\muxdock.exe'"));
    }

    #[test]
    fn encoded_command_is_base64_of_utf16le() {
        assert_eq!(base64_standard(b""), "");
        assert_eq!(base64_standard(b"f"), "Zg==");
        assert_eq!(base64_standard(b"fo"), "Zm8=");
        assert_eq!(base64_standard(b"foobar"), "Zm9vYmFy");
        assert_eq!(powershell_encoded_command("Hi"), "SABpAA==");
    }

    #[test]
    fn expands_release_channel_before_parsing_url() {
        let result = endpoint_for_channel(
            "https://updates.example/channels/{{channel}}/latest.json",
            UpdateChannel::Beta,
        );
        assert_eq!(
            result.ok().map(|url| url.to_string()),
            Some("https://updates.example/channels/beta/latest.json".to_owned())
        );
    }

    #[test]
    fn rejects_invalid_endpoint() {
        let result = endpoint_for_channel("not a URL/{{channel}}", UpdateChannel::Stable);
        assert!(
            result
                .err()
                .is_some_and(|error| error.starts_with("Invalid update endpoint:"))
        );
    }

    #[test]
    fn candidate_identity_rejects_same_version_with_changed_artifact() {
        let first = Url::parse("https://updates.example/v0.2.0/muxdock.msi").unwrap();
        let second = Url::parse("https://updates.example/v0.2.0/repacked.msi").unwrap();
        assert!(candidate_identity_matches(
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-a",
                format: UpdateFormat::Wix,
            },
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-a",
                format: UpdateFormat::Wix,
            },
        ));
        assert!(!candidate_identity_matches(
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-a",
                format: UpdateFormat::Wix,
            },
            CandidateIdentity {
                version: "0.2.0",
                url: &second,
                signature: "sig-a",
                format: UpdateFormat::Wix,
            },
        ));
        assert!(!candidate_identity_matches(
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-a",
                format: UpdateFormat::Wix,
            },
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-b",
                format: UpdateFormat::Wix,
            },
        ));
        assert!(!candidate_identity_matches(
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-a",
                format: UpdateFormat::Wix,
            },
            CandidateIdentity {
                version: "0.2.0",
                url: &first,
                signature: "sig-a",
                format: UpdateFormat::Nsis,
            },
        ));
    }

    #[test]
    fn prepared_artifact_is_shared_and_kernel_cleaned_after_last_clone() {
        let root = tempfile::tempdir().unwrap();
        let artifact = stage_verified_artifact_in(root.path(), b"signed update").unwrap();
        assert_eq!(read_prepared_artifact(&artifact).unwrap(), b"signed update");
        let clone = Arc::clone(&artifact);
        drop(artifact);
        assert_eq!(read_prepared_artifact(&clone).unwrap(), b"signed update");
        drop(clone);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    /// minisign-verify's own test vector (a prehashed signature of `test`),
    /// wrapped as the embedded key and the release manifest carry it.
    const TEST_PUBKEY_FILE: &str = "untrusted comment: minisign public key\nRWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3\n";
    const TEST_SIGNATURE_FILE: &str = "untrusted comment: signature from minisign secret key\n\
        RUQf6LRCGA9i559r3g7V1qNyJDApGip8MfqcadIgT9CuhV3EMhHoN1mGTkUidF/z7SrlQgXdy8ofjb7bNJJylDOocrCo8KLzZwo=\n\
        trusted comment: timestamp:1556193335\tfile:test\n\
        y/rUw2y8/hOUYjZU71eHp/Wo1KZ40fGy2VJEDl34XMJM+TX48Ss/17u3IvIfbVR1FkZZSNCisQbuQY+bHwhEBg==";

    fn test_pubkey() -> String {
        base64_standard(TEST_PUBKEY_FILE.as_bytes())
    }

    fn test_signature() -> String {
        base64_standard(TEST_SIGNATURE_FILE.as_bytes())
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn kept_update_is_used_again_while_its_signature_verifies() {
        let dir = tempfile::tempdir().unwrap();
        keep_verified(dir.path(), "0.1.41", b"test");
        for _run in 0..2 {
            assert_eq!(
                load_kept(dir.path(), "0.1.41", &test_signature(), &test_pubkey()),
                Some(b"test".to_vec())
            );
        }
        assert_eq!(
            load_kept(dir.path(), "0.1.42", &test_signature(), &test_pubkey()),
            None
        );
        assert_eq!(file_names(dir.path()), ["muxdock-0.1.41.update"]);
    }

    #[test]
    fn kept_update_that_no_longer_verifies_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        keep_verified(dir.path(), "0.1.41", b"replaced");
        assert_eq!(
            load_kept(dir.path(), "0.1.41", &test_signature(), &test_pubkey()),
            None
        );
        assert!(file_names(dir.path()).is_empty());
    }

    #[test]
    fn keeping_a_version_forgets_the_others() {
        let dir = tempfile::tempdir().unwrap();
        keep_verified(dir.path(), "0.1.40", b"older");
        keep_verified(dir.path(), "0.1.41", b"test");
        assert_eq!(file_names(dir.path()), ["muxdock-0.1.41.update"]);
        forget_kept_except(dir.path(), kept_file_name("0.1.41").as_deref());
        assert_eq!(file_names(dir.path()), ["muxdock-0.1.41.update"]);
        forget_kept_except(dir.path(), None);
        assert!(file_names(dir.path()).is_empty());
    }

    #[test]
    fn only_stale_partial_writes_are_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        for name in [".partial-old", ".partial-new", "notes.txt"] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        fs::File::options()
            .write(true)
            .open(dir.path().join(".partial-old"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_hours(2))
            .unwrap();
        forget_kept_except(dir.path(), None);
        assert_eq!(file_names(dir.path()), [".partial-new", "notes.txt"]);
    }

    #[test]
    fn only_plain_release_versions_name_a_kept_file() {
        assert_eq!(
            kept_file_name("0.1.41").as_deref(),
            Some("muxdock-0.1.41.update")
        );
        assert_eq!(
            kept_file_name("1.0.0-beta.1+build.5").as_deref(),
            Some("muxdock-1.0.0-beta.1+build.5.update")
        );
        let too_long = "9".repeat(65);
        for version in [
            "",
            "../0.1.41",
            "0.1.41/x",
            "0.1.41\\x",
            "0.1 41",
            &too_long,
        ] {
            assert_eq!(kept_file_name(version), None, "{version}");
        }
    }

    #[test]
    fn signature_check_accepts_only_the_signed_bytes_and_key() {
        assert!(signature_verifies(
            b"test",
            &test_signature(),
            &test_pubkey()
        ));
        assert!(!signature_verifies(
            b"tesT",
            &test_signature(),
            &test_pubkey()
        ));
        assert!(!signature_verifies(b"test", "not base64", &test_pubkey()));
        assert!(!signature_verifies(
            b"test",
            &test_signature(),
            &base64_standard(b"untrusted comment: x\nRWQ=\n")
        ));
    }

    #[test]
    fn base64_decoding_is_strict_and_inverts_the_encoder() {
        for input in [&b""[..], b"f", b"fo", b"foo", b"foobar", &[0, 255, 128, 7]] {
            assert_eq!(
                base64_decode(&base64_standard(input)).as_deref(),
                Some(input)
            );
        }
        for bad in [
            "Zg=",
            "Zg",
            "Z===",
            "Zg==Zg==",
            "A=BC",
            "Zm9\n",
            "Zm9v YmFy",
        ] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
    }
}
