//! Helper bootstrap: probe remote arch, decide which embedded binary
//! to ship, return the install command set the caller will exec over ssh.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteArch {
    LinuxX86_64,
    LinuxAarch64,
    DarwinX86_64,
    DarwinAarch64,
}

impl RemoteArch {
    #[must_use]
    pub const fn target_triple(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "x86_64-unknown-linux-musl",
            Self::LinuxAarch64 => "aarch64-unknown-linux-musl",
            Self::DarwinX86_64 => "x86_64-apple-darwin",
            Self::DarwinAarch64 => "aarch64-apple-darwin",
        }
    }
}

#[derive(Debug)]
pub enum BootstrapError {
    UnsupportedArch { os: String, arch: String },
    ProbeFailed(String),
}

impl std::fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedArch { os, arch } => {
                write!(f, "unsupported remote arch: os={os} arch={arch}")
            }
            Self::ProbeFailed(msg) => write!(f, "probe failed: {msg}"),
        }
    }
}

impl std::error::Error for BootstrapError {}

/// Output of the one-shot bash command we run on the remote:
/// `uname -s` + `uname -m` lines, in that order.
///
/// # Errors
/// Returns `BootstrapError` if the output cannot be parsed or the arch
/// isn't in our supported list.
pub fn parse_probe_output(stdout: &str) -> Result<RemoteArch, BootstrapError> {
    let mut os: Option<&str> = None;
    let mut arch: Option<&str> = None;
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("OS=") {
            os = Some(rest.trim());
        } else if let Some(rest) = line.strip_prefix("ARCH=") {
            arch = Some(rest.trim());
        }
    }
    let os = os.ok_or_else(|| BootstrapError::ProbeFailed("missing OS=".into()))?;
    let arch = arch.ok_or_else(|| BootstrapError::ProbeFailed("missing ARCH=".into()))?;

    match (os, arch) {
        ("Linux", "x86_64") => Ok(RemoteArch::LinuxX86_64),
        ("Linux", "aarch64" | "arm64") => Ok(RemoteArch::LinuxAarch64),
        ("Darwin", "x86_64") => Ok(RemoteArch::DarwinX86_64),
        ("Darwin", "arm64" | "aarch64") => Ok(RemoteArch::DarwinAarch64),
        (os, arch) => Err(BootstrapError::UnsupportedArch {
            os: os.to_string(),
            arch: arch.to_string(),
        }),
    }
}

/// The single bash one-liner whose stdout is fed back to
/// `parse_probe_output`.
#[must_use]
pub const fn probe_command() -> &'static str {
    "echo OS=$(uname -s); echo ARCH=$(uname -m)"
}

/// Shell expression printing the sha256 of `path` (a shell word such as
/// `"$f"`), or nothing. Linux has `sha256sum`; macOS has `shasum`.
fn sha256_of(path: &str) -> String {
    format!(
        "$( (sha256sum {path} 2>/dev/null || shasum -a 256 {path} 2>/dev/null) | awk '{{print $1}}')"
    )
}

/// One remote round trip that tells the caller which helper to run
/// (ADR-0240): the [`probe_command`] lines, `SHA=<sha256>` of the helper
/// installed under the caller's own `tag` (absent when there is none), and
/// one `HELPER=<tag>` line per executable helper speaking `protocol`. Parse
/// it with [`parse_inspect_output`].
#[must_use]
pub fn inspect_command(tag: &str, protocol: u32) -> String {
    format!(
        "{probe}; d=\"$HOME/.muxdock/bin\"; f=\"$d/muxdock-helper-{v}\"; \
         if [ -x \"$f\" ]; then echo SHA={sha}; fi; \
         for h in \"$d\"/muxdock-helper-*-p{protocol}; do \
         if [ -x \"$h\" ]; then echo \"HELPER=${{h##*/muxdock-helper-}}\"; fi; done; true",
        probe = probe_command(),
        v = shell_escape(tag),
        sha = sha256_of("\"$f\""),
    )
}

/// What [`inspect_command`] found on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    pub arch: RemoteArch,
    /// Lowercase sha256 of the helper installed under the caller's own tag.
    pub installed_sha: Option<String>,
    /// Install tags of every executable helper speaking the caller's
    /// protocol, the caller's own tag included when it is installed.
    pub helper_tags: Vec<String>,
}

/// Parse [`inspect_command`] output.
///
/// # Errors
/// Returns `BootstrapError` if the OS/arch lines are missing or the arch
/// isn't supported (see [`parse_probe_output`]).
pub fn parse_inspect_output(stdout: &str) -> Result<Inspection, BootstrapError> {
    let arch = parse_probe_output(stdout)?;
    let mut installed_sha = None;
    let mut helper_tags = Vec::new();
    for line in stdout.lines() {
        if let Some(sha) = line.strip_prefix("SHA=") {
            let sha = sha.trim();
            if !sha.is_empty() {
                installed_sha = Some(sha.to_ascii_lowercase());
            }
        } else if let Some(tag) = line.strip_prefix("HELPER=") {
            let tag = tag.trim();
            if !tag.is_empty() {
                helper_tags.push(tag.to_string());
            }
        }
    }
    Ok(Inspection {
        arch,
        installed_sha,
        helper_tags,
    })
}

/// The installed helper to run while this build's own helper is not on the
/// host yet (ADR-0240): among `tags` speaking `protocol`, the highest version
/// that is not newer than `own_version`. The handshake only checks the
/// protocol, so any of them answers; the closest version behaves most like
/// ours. A newer one (another machine's later release, a `1.0.0` dev build)
/// is skipped.
#[must_use]
pub fn pick_fallback_tag(tags: &[String], own_version: &str, protocol: u32) -> Option<String> {
    let own = VersionKey::parse(own_version)?;
    let suffix = format!("-p{protocol}");
    tags.iter()
        .filter_map(|tag| {
            let key = VersionKey::parse(tag.strip_suffix(&suffix)?)?;
            (key <= own).then_some((key, tag))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, tag)| tag.clone())
}

/// Ordering key for a package version: numeric core, then a release sorts
/// above its pre-releases (`0.1.33-beta.1` < `0.1.33`).
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct VersionKey {
    core: Vec<u64>,
    release: bool,
    pre: String,
}

impl VersionKey {
    fn parse(version: &str) -> Option<Self> {
        let version = version.split('+').next().unwrap_or(version);
        let (core, pre) = version
            .split_once('-')
            .map_or((version, None), |(core, pre)| (core, Some(pre)));
        let core = core
            .split('.')
            .map(|part| part.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            core,
            release: pre.is_none(),
            pre: pre.unwrap_or_default().to_string(),
        })
    }
}

/// Line [`install_command`] prints, before reading stdin, with the number of
/// upload bytes the host already holds.
pub const INSTALL_OFFSET_PREFIX: &str = "MUXDOCK_UPLOAD_OFFSET=";
/// Line [`install_command`] prints when the helper is already installed; it
/// then exits without reading stdin.
pub const INSTALL_DONE_MARKER: &str = "MUXDOCK_HELPER_INSTALLED";

/// Shell script that installs a gzipped helper read from stdin into
/// `~/.muxdock/bin/muxdock-helper-<tag>`, where `tag` is the caller's install
/// identity (package version + wire protocol version, e.g. `0.1.33-p4`).
///
/// The upload resumes (ADR-0240): bytes collect in a part file named after
/// the gzip's sha256, and the script first prints a
/// [`INSTALL_OFFSET_PREFIX`] line with that byte count, so the caller sends
/// only the rest. A
/// connection that drops mid-upload keeps what arrived for the next attempt.
/// The complete gzip is unpacked to a private temp file and renamed over the
/// target, so a stale or concurrent attempt never truncates a helper in use.
/// A part that does not unpack is discarded. When the target already has
/// `binary_sha256` the script prints [`INSTALL_DONE_MARKER`] and exits.
/// Leftovers older than a day (parts, temp files, the old scheme's `.gz`)
/// are removed.
#[must_use]
pub fn install_command(tag: &str, gz_len: usize, gz_sha256: &str, binary_sha256: &str) -> String {
    let part_id: String = shell_escape(gz_sha256).chars().take(16).collect();
    format!(
        "set -e; d=\"$HOME/.muxdock/bin\"; f=\"$d/muxdock-helper-{v}\"; mkdir -p \"$d\"; \
         if [ -x \"$f\" ] && [ \"{sha}\" = '{want}' ]; then echo {done}; exit 0; fi; \
         find \"$d\" -type f \\( -name '.muxdock-helper-*' -o -name 'muxdock-helper-*.gz' \\) \
         -mtime +0 -exec rm -f {{}} + 2>/dev/null || true; \
         p=\"$d/.muxdock-helper-{v}.{part_id}.part\"; touch \"$p\"; \
         n=$(wc -c < \"$p\" | tr -d ' '); if [ \"$n\" -gt {gz_len} ]; then : > \"$p\"; n=0; fi; \
         echo \"{offset}$n\"; cat >> \"$p\"; n=$(wc -c < \"$p\" | tr -d ' '); \
         if [ \"$n\" -lt {gz_len} ]; then echo \"upload stopped at $n of {gz_len} bytes; kept for resume\" >&2; exit 3; fi; \
         t=\"$d/.muxdock-helper-{v}.$$\"; \
         if [ \"$n\" -eq {gz_len} ] && gunzip -c < \"$p\" > \"$t\" && chmod +x \"$t\" && mv -f \"$t\" \"$f\"; \
         then rm -f \"$p\"; else rm -f \"$p\" \"$t\"; echo 'helper upload did not unpack; discarded' >&2; exit 4; fi",
        v = shell_escape(tag),
        sha = sha256_of("\"$f\""),
        want = shell_escape(binary_sha256).to_ascii_lowercase(),
        done = INSTALL_DONE_MARKER,
        offset = INSTALL_OFFSET_PREFIX,
    )
}

/// What [`install_command`] reported before reading the upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallReply {
    AlreadyInstalled,
    ResumeAt(usize),
}

/// Parse one stdout line of [`install_command`]; other lines (shell rc
/// noise) give `None`.
#[must_use]
pub fn parse_install_reply(line: &str) -> Option<InstallReply> {
    let line = line.trim();
    if line == INSTALL_DONE_MARKER {
        return Some(InstallReply::AlreadyInstalled);
    }
    line.strip_prefix(INSTALL_OFFSET_PREFIX)?
        .parse()
        .ok()
        .map(InstallReply::ResumeAt)
}

/// How a successful [`upload_helper`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadOutcome {
    /// The host already had this helper; nothing was sent.
    AlreadyInstalled,
    /// The helper was installed; the first `resumed_from` bytes were already
    /// on the host from an earlier attempt.
    Installed { resumed_from: usize },
}

/// Run `command` (a remote shell running [`install_command`]) and send it
/// the part of `gz` the host does not have yet. The child is killed if it
/// runs past `deadline`; what arrived stays on the host for the next try.
///
/// # Errors
/// Spawn and pipe errors, a script that ends without reporting its offset,
/// and a non-zero exit (with the script's stderr).
pub fn upload_helper(
    mut command: Command,
    gz: &[u8],
    deadline: Duration,
) -> std::io::Result<UploadOutcome> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::configure_background_command(&mut command);
    let started = std::time::Instant::now();
    let mut child = command.spawn()?;
    let _kill = crate::proc_kill::arm_kill(child.id(), deadline);
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });
    let fed = feed_upload(&mut child, gz);
    drop(child.stdin.take());
    let status = child.wait();
    let stderr = stderr
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    let timed_out = started.elapsed() >= deadline;
    let failure = |what: String| {
        let what = if timed_out {
            format!(
                "{what}; stopped at the {}s deadline, the host keeps what arrived",
                deadline.as_secs()
            )
        } else {
            what
        };
        let stderr = stderr.trim();
        if stderr.is_empty() {
            std::io::Error::other(what)
        } else {
            std::io::Error::other(format!("{what}: {stderr}"))
        }
    };
    let reply = fed.map_err(|error| failure(format!("helper upload failed ({error})")))?;
    let status = status?;
    if !status.success() {
        return Err(failure(format!("helper install exit {:?}", status.code())));
    }
    Ok(match reply {
        InstallReply::AlreadyInstalled => UploadOutcome::AlreadyInstalled,
        InstallReply::ResumeAt(offset) => UploadOutcome::Installed {
            resumed_from: offset,
        },
    })
}

fn feed_upload(child: &mut Child, gz: &[u8]) -> std::io::Result<InstallReply> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("helper install: no stdout pipe"))?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let reply = loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the install script ended before reporting its upload offset",
            ));
        }
        if let Some(reply) = parse_install_reply(&line) {
            break reply;
        }
    };
    if let InstallReply::ResumeAt(offset) = reply {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("helper install: no stdin pipe"))?;
        stdin.write_all(gz.get(offset..).unwrap_or_default())?;
        // Dropping stdin here sends EOF, which ends the remote `cat`.
    }
    // The script prints nothing more; drain until it exits so it never
    // blocks on a full pipe.
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
    Ok(reply)
}

/// Lowercase hex sha256 of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex_digest(Sha256::digest(bytes).as_slice())
}

/// Lowercase hex sha256 of the executable inside the gzipped helper `gz`,
/// which is what the host's `sha256sum` reports for the installed helper.
///
/// # Errors
/// Returns the decoder error when `gz` is not valid gzip.
pub fn decompressed_sha256(gz: &[u8]) -> std::io::Result<String> {
    let mut decoder = GzDecoder::new(gz);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8 * 1024];
    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_digest(hasher.finalize().as_slice()))
}

fn hex_digest(digest: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Bash one-liner to exec the installed helper. `tag` is the install
/// identity (see [`install_command`]).
#[must_use]
pub fn exec_command(tag: &str) -> String {
    format!(
        "exec ~/.muxdock/bin/muxdock-helper-{v}",
        v = shell_escape(tag)
    )
}

fn shell_escape(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct Bootstrap {
    pub arch: RemoteArch,
    pub helper_version: String,
    pub helper_bytes_gz: &'static [u8],
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn probe_linux_x86_64() {
        let out = "OS=Linux\nARCH=x86_64\n";
        assert_eq!(parse_probe_output(out).unwrap(), RemoteArch::LinuxX86_64);
    }

    #[test]
    fn probe_linux_aarch64_accepted_under_both_names() {
        assert_eq!(
            parse_probe_output("OS=Linux\nARCH=aarch64").unwrap(),
            RemoteArch::LinuxAarch64
        );
        assert_eq!(
            parse_probe_output("OS=Linux\nARCH=arm64").unwrap(),
            RemoteArch::LinuxAarch64
        );
    }

    #[test]
    fn probe_darwin_arm64() {
        assert_eq!(
            parse_probe_output("OS=Darwin\nARCH=arm64").unwrap(),
            RemoteArch::DarwinAarch64
        );
    }

    #[test]
    fn probe_unsupported_arch_errors() {
        match parse_probe_output("OS=Linux\nARCH=riscv64") {
            Err(BootstrapError::UnsupportedArch { os, arch }) => {
                assert_eq!(os, "Linux");
                assert_eq!(arch, "riscv64");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn version_shell_escape_keeps_safe_chars() {
        let cmd = install_command("0.0.0-alpha.1", 10, "ab", "cd");
        assert!(cmd.contains("muxdock-helper-0.0.0-alpha.1"));
        assert!(!cmd.contains(';'.to_string().repeat(3).as_str()));
    }

    #[test]
    fn version_shell_escape_strips_unsafe_chars() {
        let cmd = install_command("0.0.0;rm -rf /", 10, "ab;x", "cd'y");
        assert!(!cmd.contains("rm -rf /"));
        assert!(cmd.contains("muxdock-helper-0.0.0_rm_-rf__"));
        assert!(!cmd.contains("ab;x") && !cmd.contains("cd'y"));
        assert!(inspect_command("0.0.0;rm -rf /", 4).contains("muxdock-helper-0.0.0_rm_-rf__"));
    }

    #[test]
    fn install_command_resumes_into_a_part_named_by_the_gzip_hash() {
        let gz_sha = "0123456789abcdef0123456789abcdef";
        let cmd = install_command("0.1.33-p4", 3_434_153, gz_sha, "FEED");
        assert!(cmd.contains("/.muxdock-helper-0.1.33-p4.0123456789abcdef.part"));
        assert!(
            !cmd.contains("0123456789abcdef0"),
            "part id is 16 hex chars"
        );
        assert!(cmd.contains("-gt 3434153") && cmd.contains("-lt 3434153"));
        assert!(cmd.contains(INSTALL_OFFSET_PREFIX) && cmd.contains(INSTALL_DONE_MARKER));
        assert!(cmd.contains("= 'feed' ]"), "binary sha compares lowercase");
        // The target is only ever replaced by a rename, never truncated in place.
        assert!(cmd.contains("mv -f \"$t\" \"$f\""));
        assert!(!cmd.contains("> \"$f\"") && !cmd.contains("gunzip -f"));
    }

    #[test]
    fn install_reply_lines_parse_and_noise_is_ignored() {
        assert_eq!(
            parse_install_reply("MUXDOCK_UPLOAD_OFFSET=2260992\n"),
            Some(InstallReply::ResumeAt(2_260_992))
        );
        assert_eq!(
            parse_install_reply("MUXDOCK_HELPER_INSTALLED\r\n"),
            Some(InstallReply::AlreadyInstalled)
        );
        assert_eq!(parse_install_reply("Welcome to Ubuntu"), None);
        assert_eq!(parse_install_reply("MUXDOCK_UPLOAD_OFFSET="), None);
    }

    #[test]
    fn inspect_output_carries_arch_sha_and_same_protocol_helpers() {
        let out = "OS=Linux\nARCH=x86_64\nSHA=ABCD\nHELPER=0.1.32-p4\nHELPER=0.1.33-p4\n";
        let inspection = parse_inspect_output(out).unwrap();
        assert_eq!(inspection.arch, RemoteArch::LinuxX86_64);
        assert_eq!(inspection.installed_sha.as_deref(), Some("abcd"));
        assert_eq!(inspection.helper_tags, ["0.1.32-p4", "0.1.33-p4"]);

        let bare = parse_inspect_output("OS=Darwin\nARCH=arm64\nSHA=\n").unwrap();
        assert_eq!(bare.installed_sha, None);
        assert!(bare.helper_tags.is_empty());
        assert!(parse_inspect_output("SHA=abcd\n").is_err());
    }

    fn tags(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn fallback_is_the_newest_helper_not_newer_than_ours() {
        // nova on 2026-11-27: a 1.0.0 dev build and many releases, no 0.1.33.
        let installed = tags(&[
            "0.0.0-p4",
            "0.1.0-p4",
            "0.1.9-p4",
            "0.1.10-p4",
            "0.1.32-p4",
            "0.1.30-p4",
            "1.0.0-p4",
        ]);
        assert_eq!(
            pick_fallback_tag(&installed, "0.1.33", 4).as_deref(),
            Some("0.1.32-p4")
        );
        // Our own tag (another build of the same version) is the closest of all.
        let with_own = tags(&["0.1.32-p4", "0.1.33-p4"]);
        assert_eq!(
            pick_fallback_tag(&with_own, "0.1.33", 4).as_deref(),
            Some("0.1.33-p4")
        );
    }

    #[test]
    fn fallback_ignores_other_protocols_newer_versions_and_junk() {
        assert_eq!(
            pick_fallback_tag(
                &tags(&["0.1.32-p3", "0.1.32-p40", "0.2.0-p4", "x.y-p4"]),
                "0.1.33",
                4
            ),
            None
        );
        assert_eq!(
            pick_fallback_tag(&tags(&["0.1.32-p4"]), "not-a-version", 4),
            None
        );
        assert_eq!(pick_fallback_tag(&[], "0.1.33", 4), None);
    }

    #[test]
    fn fallback_ranks_a_release_above_its_pre_releases() {
        let installed = tags(&["0.1.33-beta.2-p4", "0.1.32-p4"]);
        assert_eq!(
            pick_fallback_tag(&installed, "0.1.33", 4).as_deref(),
            Some("0.1.33-beta.2-p4")
        );
        assert_eq!(
            pick_fallback_tag(&installed, "0.1.33-beta.1", 4).as_deref(),
            Some("0.1.32-p4")
        );
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn decompressed_sha_is_the_sha_of_the_unpacked_bytes() {
        let binary = b"helper bytes".repeat(1000);
        assert_eq!(
            decompressed_sha256(&gzip(&binary)).unwrap(),
            sha256_hex(&binary)
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(decompressed_sha256(b"not gzip").is_err());
    }

    /// End-to-end: the real install script under `sh` with `HOME` pointed at
    /// a temp dir stands in for the ssh session.
    #[cfg(unix)]
    mod script {
        use super::*;
        use std::path::Path;

        fn sh(home: &Path, script: &str) -> Command {
            let mut command = Command::new("sh");
            command.arg("-c").arg(script).env("HOME", home);
            command
        }

        fn part_files(bin: &Path) -> Vec<std::path::PathBuf> {
            std::fs::read_dir(bin)
                .map(|dir| {
                    dir.flatten()
                        .map(|entry| entry.path())
                        .filter(|path| path.extension().is_some_and(|ext| ext == "part"))
                        .collect()
                })
                .unwrap_or_default()
        }

        #[test]
        fn upload_resumes_after_a_dropped_connection_and_installs_by_rename() {
            let home = tempfile::tempdir().unwrap();
            let binary: Vec<u8> = (0..400_000u32).map(|i| (i * 7 % 251) as u8).collect();
            let gz = gzip(&binary);
            let script =
                install_command("9.9.9-p4", gz.len(), &sha256_hex(&gz), &sha256_hex(&binary));
            let bin = home.path().join(".muxdock/bin");
            let target = bin.join("muxdock-helper-9.9.9-p4");
            let deadline = Duration::from_secs(60);

            // The link drops halfway: the script keeps what arrived.
            let half = gz.len() / 2;
            let first = upload_helper(sh(home.path(), &script), &gz[..half], deadline);
            assert!(first.is_err(), "a short upload must not install");
            assert!(!target.exists());
            let parts = part_files(&bin);
            assert_eq!(parts.len(), 1);
            assert_eq!(std::fs::metadata(&parts[0]).unwrap().len(), half as u64);

            // The next attempt sends only the rest.
            let second = upload_helper(sh(home.path(), &script), &gz, deadline).unwrap();
            assert_eq!(second, UploadOutcome::Installed { resumed_from: half });
            assert_eq!(std::fs::read(&target).unwrap(), binary);
            assert!(part_files(&bin).is_empty());

            // Once installed, nothing is sent again.
            let third = upload_helper(sh(home.path(), &script), &gz, deadline).unwrap();
            assert_eq!(third, UploadOutcome::AlreadyInstalled);
        }

        #[test]
        fn a_part_that_does_not_unpack_is_discarded_and_the_helper_kept() {
            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join(".muxdock/bin");
            std::fs::create_dir_all(&bin).unwrap();
            let target = bin.join("muxdock-helper-9.9.9-p4");
            std::fs::write(&target, b"older helper").unwrap();

            let binary = b"new helper".repeat(5000);
            let gz = gzip(&binary);
            let gz_sha = sha256_hex(&gz);
            let script = install_command("9.9.9-p4", gz.len(), &gz_sha, &sha256_hex(&binary));
            // A full-length part interleaved by another writer.
            let part = bin.join(format!(".muxdock-helper-9.9.9-p4.{}.part", &gz_sha[..16]));
            std::fs::write(&part, vec![b'x'; gz.len()]).unwrap();

            let deadline = Duration::from_secs(60);
            assert!(upload_helper(sh(home.path(), &script), &gz, deadline).is_err());
            assert!(!part.exists(), "a corrupt part must be discarded");
            assert_eq!(std::fs::read(&target).unwrap(), b"older helper");

            let retry = upload_helper(sh(home.path(), &script), &gz, deadline).unwrap();
            assert_eq!(retry, UploadOutcome::Installed { resumed_from: 0 });
            assert_eq!(std::fs::read(&target).unwrap(), binary);
        }

        #[test]
        fn inspect_lists_same_protocol_helpers_and_our_sha() {
            use std::os::unix::fs::PermissionsExt as _;
            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join(".muxdock/bin");
            std::fs::create_dir_all(&bin).unwrap();
            for (name, mode) in [
                ("muxdock-helper-0.1.32-p4", 0o755),
                ("muxdock-helper-0.1.33-p4", 0o755),
                ("muxdock-helper-0.1.31-p4", 0o644),
                ("muxdock-helper-0.1.31-p3", 0o755),
                ("muxdock-helper-0.1.33-p4.gz", 0o755),
            ] {
                let path = bin.join(name);
                std::fs::write(&path, name).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            let out = sh(home.path(), &inspect_command("0.1.33-p4", 4))
                .output()
                .unwrap();
            assert!(out.status.success());
            let mut inspection =
                parse_inspect_output(&String::from_utf8_lossy(&out.stdout)).unwrap();
            inspection.helper_tags.sort();
            assert_eq!(inspection.helper_tags, ["0.1.32-p4", "0.1.33-p4"]);
            assert_eq!(
                inspection.installed_sha,
                Some(sha256_hex(b"muxdock-helper-0.1.33-p4"))
            );

            let empty = tempfile::tempdir().unwrap();
            let out = sh(empty.path(), &inspect_command("0.1.33-p4", 4))
                .output()
                .unwrap();
            assert!(out.status.success(), "no helpers is not an error");
            let inspection = parse_inspect_output(&String::from_utf8_lossy(&out.stdout)).unwrap();
            assert_eq!(inspection.installed_sha, None);
            assert!(inspection.helper_tags.is_empty());
        }
    }
}
