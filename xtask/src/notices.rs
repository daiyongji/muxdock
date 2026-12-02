//! Third-party license notices shipped with the desktop packages (ADR-0231).
//!
//! `cargo xtask third-party-notices` runs cargo-about over the workspace and
//! writes [`NOTICES_PATH`]. The file is committed, so release machines need no
//! cargo-about. Its header records a digest of the third-party entries in
//! `Cargo.lock`; [`verify`] fails when a dependency changed after the file
//! was generated, which the workspace tests and `release-build` both check.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Generated notices, relative to the workspace root.
pub const NOTICES_PATH: &str = "packaging/licenses/ThirdPartyNotices.txt";
/// cargo-about configuration, relative to the workspace root.
const ABOUT_CONFIG_PATH: &str = "packaging/licenses/about.toml";
/// Header line that carries the `Cargo.lock` digest.
const DIGEST_PREFIX: &str = "Cargo.lock digest: ";
const RULE: &str =
    "================================================================================";
const THIN_RULE: &str =
    "--------------------------------------------------------------------------------";

/// `MuxDock`'s own crates: the workspace members, all path dependencies.
fn is_workspace_crate(name: &str) -> bool {
    name == "xtask" || name.starts_with("muxdock")
}

/// Regenerate [`NOTICES_PATH`] with cargo-about.
pub fn generate(root: &Path) -> bool {
    match try_generate(root) {
        Ok(path) => {
            eprintln!("[xtask] wrote {path}");
            true
        }
        Err(error) => {
            eprintln!("[xtask] {error}");
            false
        }
    }
}

fn try_generate(root: &Path) -> Result<String, String> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let scratch =
        std::env::temp_dir().join(format!("muxdock-about-{}-{nonce}.json", std::process::id()));
    let status = Command::new("cargo")
        .current_dir(root)
        .args([
            "about",
            "generate",
            "--workspace",
            "--locked",
            "--fail",
            "--format",
            "json",
            "--config",
            ABOUT_CONFIG_PATH,
            "--output-file",
        ])
        .arg(&scratch)
        .status();
    if !matches!(status, Ok(status) if status.success()) {
        let _ = std::fs::remove_file(&scratch);
        return Err(
            "cargo about failed. Install cargo-about 0.9.3: on Windows use the prebuilt \
             release binary (cargo install needs a C compiler for mimalloc), elsewhere \
             `cargo install cargo-about --locked --features cli`"
                .to_owned(),
        );
    }
    let json = std::fs::read(&scratch);
    let _ = std::fs::remove_file(&scratch);
    let json = json.map_err(|error| format!("cannot read cargo-about output: {error}"))?;
    let about: Value = serde_json::from_slice(&json)
        .map_err(|error| format!("cargo-about output is not JSON: {error}"))?;
    let lock = read(root, "Cargo.lock")?;
    let notices = render(&about, &lock_digest(&lock)?)?;
    let path = root.join(NOTICES_PATH);
    std::fs::write(&path, notices)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(NOTICES_PATH.to_owned())
}

/// Fail when [`NOTICES_PATH`] was generated for a different `Cargo.lock`.
pub fn verify(root: &Path) -> Result<(), String> {
    let lock = read(root, "Cargo.lock")?;
    let notices = read(root, NOTICES_PATH)?;
    let expected = lock_digest(&lock)?;
    let recorded = notices
        .lines()
        .take(20)
        .find_map(|line| line.strip_prefix(DIGEST_PREFIX))
        .ok_or_else(|| format!("{NOTICES_PATH} has no `{DIGEST_PREFIX}` header line"))?;
    if recorded.trim() != expected {
        return Err(format!(
            "{NOTICES_PATH} is stale: dependencies in Cargo.lock changed. \
             Run `cargo xtask third-party-notices` and commit the result."
        ));
    }
    Ok(())
}

fn read(root: &Path, relative: &str) -> Result<String, String> {
    let path = root.join(relative);
    std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))
}

/// SHA-256 over the sorted `name version source` lines of every third-party
/// package in `Cargo.lock`. Workspace crates are skipped, so a version bump
/// does not invalidate the notices; checksums are skipped because the source
/// and version already identify the code.
pub fn lock_digest(lock: &str) -> Result<String, String> {
    let document: toml_edit::DocumentMut = lock
        .parse()
        .map_err(|error| format!("Cargo.lock is invalid TOML: {error}"))?;
    let packages = document
        .get("package")
        .and_then(toml_edit::Item::as_array_of_tables)
        .ok_or_else(|| "Cargo.lock has no [[package]] entries".to_owned())?;
    let mut entries = BTreeSet::new();
    for package in packages {
        let field = |key: &str| package.get(key).and_then(toml_edit::Item::as_str);
        let (Some(name), Some(version)) = (field("name"), field("version")) else {
            return Err("Cargo.lock has a package without name or version".to_owned());
        };
        let source = field("source");
        if source.is_none() && is_workspace_crate(name) {
            continue;
        }
        entries.insert(format!("{name} {version} {}", source.unwrap_or("path")));
    }
    let joined = entries.into_iter().collect::<Vec<_>>().join("\n");
    Ok(crate::sha256_hex(joined.as_bytes()))
}

struct Group<'a> {
    id: &'a str,
    name: &'a str,
    text: String,
    crates: BTreeSet<(String, String, Option<String>)>,
}

/// Render cargo-about's JSON as the plain-text notices file.
pub fn render(about: &Value, digest: &str) -> Result<String, String> {
    let licenses = about
        .get("licenses")
        .and_then(Value::as_array)
        .ok_or_else(|| "cargo-about output has no licenses array".to_owned())?;
    let mut groups = Vec::new();
    for license in licenses {
        let text_of = |key: &str| license.get(key).and_then(Value::as_str);
        let (Some(id), Some(name), Some(text)) = (text_of("id"), text_of("name"), text_of("text"))
        else {
            return Err("cargo-about license entry lacks id, name or text".to_owned());
        };
        let mut crates = BTreeSet::new();
        for user in license
            .get("used_by")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let krate = user.get("crate").unwrap_or(&Value::Null);
            let field = |key: &str| krate.get(key).and_then(Value::as_str);
            let (Some(crate_name), Some(version)) = (field("name"), field("version")) else {
                return Err(format!(
                    "cargo-about lists a {id} user without name or version"
                ));
            };
            if field("source").is_none() && is_workspace_crate(crate_name) {
                continue;
            }
            crates.insert((
                crate_name.to_owned(),
                version.to_owned(),
                field("repository").map(str::to_owned),
            ));
        }
        if crates.is_empty() {
            continue;
        }
        groups.push(Group {
            id,
            name,
            text: normalise_text(text),
            crates,
        });
    }
    groups.sort_by(|left, right| {
        (left.id, left.crates.first()).cmp(&(right.id, right.crates.first()))
    });

    let crate_count = groups
        .iter()
        .flat_map(|group| {
            group
                .crates
                .iter()
                .map(|(name, version, _)| (name, version))
        })
        .collect::<BTreeSet<_>>()
        .len();
    let mut out = String::new();
    out.push_str("MuxDock third-party notices\n\n");
    out.push_str(
        "MuxDock is licensed under the MIT License (see the MuxDock license file).\n\
         It includes the open-source Rust crates listed below. Each section names a\n\
         license, the crates distributed under that text, and the text itself.\n\
         The bundled fonts and the ANGLE runtime ship their own license files.\n\n",
    );
    out.push_str("Generated by `cargo xtask third-party-notices` with cargo-about. Do not edit.\n");
    let _ = writeln!(out, "{DIGEST_PREFIX}{digest}");
    let _ = writeln!(out, "Crates: {crate_count}");
    for group in &groups {
        let _ = write!(out, "\n{RULE}\n{} ({})\n\nUsed by:\n", group.name, group.id);
        for (name, version, repository) in &group.crates {
            match repository {
                Some(repository) => {
                    let _ = writeln!(out, "- {name} {version} <{repository}>");
                }
                None => {
                    let _ = writeln!(out, "- {name} {version}");
                }
            }
        }
        let _ = write!(out, "{THIN_RULE}\n\n{}\n", group.text);
    }
    Ok(out)
}

/// LF line endings, no trailing spaces, no leading or trailing blank lines.
fn normalise_text(text: &str) -> String {
    let lines = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(str::trim_end)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let first = lines.iter().position(|line| !line.is_empty()).unwrap_or(0);
    let last = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(0, |index| index + 1);
    lines.get(first..last).unwrap_or_default().join("\n")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{lock_digest, render, verify};
    use serde_json::json;

    const LOCK: &str = r#"
version = 4

[[package]]
name = "muxdock"
version = "0.1.33"
dependencies = ["serde"]

[[package]]
name = "serde"
version = "1.0.200"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa"

[[package]]
name = "iced_wgpu"
version = "0.14.0"
"#;

    #[test]
    fn committed_notices_match_cargo_lock() {
        // Fails after a dependency change until the notices are regenerated
        // with `cargo xtask third-party-notices`.
        verify(&crate::workspace_root()).unwrap();
    }

    #[test]
    fn lock_digest_ignores_workspace_versions_and_checksums() {
        let base = lock_digest(LOCK).unwrap();
        let bumped = LOCK.replace("0.1.33", "0.1.34").replace("aaaa", "bbbb");
        assert_eq!(lock_digest(&bumped).unwrap(), base);
    }

    #[test]
    fn lock_digest_changes_with_third_party_and_vendored_crates() {
        let base = lock_digest(LOCK).unwrap();
        assert_ne!(
            lock_digest(&LOCK.replace("1.0.200", "1.0.201")).unwrap(),
            base
        );
        assert_ne!(
            lock_digest(&LOCK.replace("0.14.0", "0.14.1")).unwrap(),
            base
        );
    }

    #[test]
    fn render_drops_workspace_crates_and_normalises_text() {
        let about = json!({
            "licenses": [
                {
                    "id": "MIT",
                    "name": "MIT License",
                    "text": "\r\nCopyright (c) serde  \r\n\r\nPermission granted.\r\n\r\n",
                    "used_by": [
                        { "crate": { "name": "serde", "version": "1.0.200",
                            "source": "registry+https://github.com/rust-lang/crates.io-index",
                            "repository": "https://github.com/serde-rs/serde" } },
                        { "crate": { "name": "muxdock-core", "version": "0.1.33", "source": null } }
                    ]
                },
                {
                    "id": "MIT",
                    "name": "MIT License",
                    "text": "Copyright MuxDock",
                    "used_by": [
                        { "crate": { "name": "muxdock", "version": "0.1.33", "source": null } }
                    ]
                },
                {
                    "id": "Apache-2.0",
                    "name": "Apache License 2.0",
                    "text": "Apache text",
                    "used_by": [
                        { "crate": { "name": "iced_wgpu", "version": "0.14.0", "source": null } }
                    ]
                }
            ]
        });
        let out = render(&about, "abc").unwrap();
        assert!(out.contains("Cargo.lock digest: abc\nCrates: 2\n"));
        assert!(!out.contains("muxdock-core"));
        assert!(!out.contains("Copyright MuxDock"));
        assert!(out.contains("- serde 1.0.200 <https://github.com/serde-rs/serde>\n"));
        assert!(out.contains("- iced_wgpu 0.14.0\n"));
        assert!(out.contains("\n\nCopyright (c) serde\n\nPermission granted.\n"));
        let apache = out.find("\nApache License 2.0 (Apache-2.0)\n").unwrap();
        let mit = out.find("\nMIT License (MIT)\n").unwrap();
        assert!(apache < mit, "sections are sorted by license id");
        assert_eq!(out.matches("\nMIT License (MIT)\n").count(), 1);
        assert!(out.lines().all(|line| line == line.trim_end()));
    }
}
