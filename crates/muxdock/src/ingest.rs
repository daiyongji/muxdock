//! File-ingest pipeline: normalize dropped/pasted content into `IngestItem`s,
//! then resolve each against the focused session's `DockTarget` into a
//! `RefPlan` (what to stage/upload/translate, and the `@<ref>` text to inject).
//!
//! This module is pure (no I/O). The executor in `ingest_exec` runs the plan.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::session::DockTarget;
use muxdock_platform::path_translate::windows_to_wsl_mount;

/// One unit of dropped/pasted content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestItem {
    /// A real file already on the host (dropped file / Explorer-copied file).
    Path(PathBuf),
    /// In-memory bytes with no path (a pasted screenshot).
    Bytes {
        data: Vec<u8>,
        suggested_name: String,
    },
}

/// What the executor must physically do for one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefAction {
    /// Reference an existing host path as-is. No I/O.
    None,
    /// Write `data` to the given local absolute path before referencing it.
    StageLocal { dest: PathBuf, data: Vec<u8> },
    /// Ensure `local` exists (already on disk, or staged), then upload it to
    /// `remote_path` on the focused SSH session's host.
    UploadSsh {
        local: LocalSource,
        remote_path: String,
    },
    /// Write `data` to a Windows temp file, then reference its `/mnt` path.
    StageWslTemp { name: String, data: Vec<u8> },
}

/// Where the bytes for an upload come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalSource {
    /// An existing host path.
    Existing(PathBuf),
    /// Bytes to write to a local temp file named `name` first.
    Bytes { name: String, data: Vec<u8> },
}

/// A resolved plan for one item: the physical action plus the bare reference
/// text (no leading `@`, no spacing — `assemble_inject_text` adds those).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefPlan {
    pub action: RefAction,
    /// The reference string the agent sees after `@`, e.g.
    /// `.muxdock/upload/a.png`, `/mnt/c/Users/me/a.png`, or `C:\Users\me\a.png`.
    pub reference: String,
}

/// Outcome of resolving an unsupported target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Plan(RefPlan),
    /// Target can't accept files (Container/Unsupported). Carries a flash msg.
    Unsupported,
}

const UPLOAD_SUBDIR: &str = ".muxdock/upload";

/// Pick a collision-free file name within this session, recording it.
fn unique_name(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let (stem, ext) = split_ext(base);
    for seq in 1..u32::MAX {
        let candidate = if ext.is_empty() {
            format!("{stem}-{seq}")
        } else {
            format!("{stem}-{seq}.{ext}")
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    base.to_string()
}

/// Split "a.tar.gz" → ("a.tar", "gz"); "noext" → ("noext", "").
fn split_ext(name: &str) -> (String, String) {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), ext.to_string()),
        _ => (name.to_string(), String::new()),
    }
}

fn file_name_of(p: &std::path::Path) -> String {
    let raw = p.to_string_lossy();
    raw.rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())
        .map_or_else(|| "file".to_string(), str::to_owned)
}

/// Resolve one item against `target`. `used_names` dedups names within the
/// session (mutated). `project_path` is the remote project root for SSH
/// (ignored otherwise).
#[must_use]
pub fn resolve_ref(
    item: &IngestItem,
    target: &DockTarget,
    used_names: &mut HashSet<String>,
) -> Resolution {
    match target {
        DockTarget::Local => resolve_local(item, used_names),
        DockTarget::Ssh { project_path, .. } => resolve_ssh(item, project_path, used_names),
        DockTarget::Wsl { .. } => resolve_wsl(item, used_names),
        DockTarget::Unsupported => Resolution::Unsupported,
    }
}

fn resolve_local(item: &IngestItem, used: &mut HashSet<String>) -> Resolution {
    match item {
        IngestItem::Path(p) => Resolution::Plan(RefPlan {
            action: RefAction::None,
            reference: p.to_string_lossy().into_owned(),
        }),
        IngestItem::Bytes {
            data,
            suggested_name,
        } => {
            let name = unique_name(suggested_name, used);
            // Relative reference; executor resolves dest against the session cwd.
            Resolution::Plan(RefPlan {
                action: RefAction::StageLocal {
                    dest: PathBuf::from(UPLOAD_SUBDIR).join(&name),
                    data: data.clone(),
                },
                reference: format!("{UPLOAD_SUBDIR}/{name}"),
            })
        }
    }
}

fn resolve_ssh(item: &IngestItem, project_path: &str, used: &mut HashSet<String>) -> Resolution {
    let (name, local) = match item {
        IngestItem::Path(p) => (
            unique_name(&file_name_of(p), used),
            LocalSource::Existing(p.clone()),
        ),
        IngestItem::Bytes {
            data,
            suggested_name,
        } => {
            let name = unique_name(suggested_name, used);
            (
                name.clone(),
                LocalSource::Bytes {
                    name,
                    data: data.clone(),
                },
            )
        }
    };
    let remote_path = format!(
        "{}/{UPLOAD_SUBDIR}/{name}",
        project_path.trim_end_matches('/')
    );
    Resolution::Plan(RefPlan {
        action: RefAction::UploadSsh { local, remote_path },
        reference: format!("{UPLOAD_SUBDIR}/{name}"),
    })
}

fn resolve_wsl(item: &IngestItem, used: &mut HashSet<String>) -> Resolution {
    match item {
        IngestItem::Path(p) => {
            let reference =
                windows_to_wsl_mount(p).unwrap_or_else(|| p.to_string_lossy().into_owned());
            Resolution::Plan(RefPlan {
                action: RefAction::None,
                reference,
            })
        }
        IngestItem::Bytes {
            data,
            suggested_name,
        } => {
            let name = unique_name(suggested_name, used);
            // Executor writes to a Windows temp dir and fills the real /mnt
            // path back into `reference` (it knows the temp dir); we emit a
            // placeholder the executor replaces. To keep this pure+testable,
            // the executor recomputes the reference from the staged path.
            Resolution::Plan(RefPlan {
                action: RefAction::StageWslTemp {
                    name,
                    data: data.clone(),
                },
                reference: String::new(), // filled by executor post-stage
            })
        }
    }
}

/// Assemble the final byte string to inject for a set of resolved references.
/// Always one leading + one trailing space (best-effort spacing — we can't
/// read the agent's input buffer). References join space-separated.
#[must_use]
pub fn assemble_inject_text(references: &[String]) -> String {
    let joined = references
        .iter()
        .filter(|r| !r.is_empty())
        .map(|r| format!("@{r}"))
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        String::new()
    } else {
        format!(" {joined} ")
    }
}

/// Screenshot file name: `muxdock-paste-<millis>-<seq>.png`. `seq` disambiguates
/// same-millisecond pastes within a session.
#[must_use]
pub fn screenshot_name(millis: i64, seq: u32) -> String {
    format!("muxdock-paste-{millis}-{seq}.png")
}

/// Encode raw RGBA (from `arboard`) to PNG bytes.
///
/// # Errors
/// Returns a message if the buffer size doesn't match `width*height*4` or the
/// encoder fails.
pub fn encode_rgba_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, String> {
    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder};
    let expected = width.checked_mul(height).and_then(|n| n.checked_mul(4));
    if expected != Some(rgba.len()) {
        return Err(format!("image buffer {} != {width}x{height}x4", rgba.len()));
    }
    let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
        return Err(format!("image dimensions {width}x{height} exceed u32"));
    };
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(rgba, w, h, ExtendedColorType::Rgba8)
        .map_err(|e| format!("png encode: {e}"))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    fn names() -> HashSet<String> {
        HashSet::new()
    }

    #[test]
    fn local_path_references_absolute_in_place() {
        let item = IngestItem::Path(PathBuf::from(r"C:\Users\me\a.png"));
        let r = resolve_ref(&item, &DockTarget::Local, &mut names());
        assert_eq!(
            r,
            Resolution::Plan(RefPlan {
                action: RefAction::None,
                reference: r"C:\Users\me\a.png".into(),
            })
        );
    }

    #[test]
    fn local_bytes_stage_into_upload_dir() {
        let item = IngestItem::Bytes {
            data: vec![1, 2],
            suggested_name: "shot.png".into(),
        };
        let r = resolve_ref(&item, &DockTarget::Local, &mut names());
        let Resolution::Plan(plan) = r else {
            panic!("expected plan")
        };
        assert_eq!(plan.reference, ".muxdock/upload/shot.png");
        assert_eq!(
            plan.action,
            RefAction::StageLocal {
                dest: PathBuf::from(".muxdock/upload").join("shot.png"),
                data: vec![1, 2],
            }
        );
    }

    #[test]
    fn ssh_path_uploads_to_project_relative_dir() {
        let item = IngestItem::Path(PathBuf::from(r"C:\x\report.pdf"));
        let target = DockTarget::Ssh {
            host_arg: "me@h".into(),
            port: None,
            project_path: "/home/me/proj".into(),
        };
        let r = resolve_ref(&item, &target, &mut names());
        let Resolution::Plan(plan) = r else {
            panic!("expected plan")
        };
        assert_eq!(plan.reference, ".muxdock/upload/report.pdf");
        assert_eq!(
            plan.action,
            RefAction::UploadSsh {
                local: LocalSource::Existing(PathBuf::from(r"C:\x\report.pdf")),
                remote_path: "/home/me/proj/.muxdock/upload/report.pdf".into(),
            }
        );
    }

    #[test]
    fn ssh_trims_trailing_slash_on_project_path() {
        let item = IngestItem::Path(PathBuf::from(r"C:\x\a.txt"));
        let target = DockTarget::Ssh {
            host_arg: "h".into(),
            port: None,
            project_path: "/home/me/proj/".into(),
        };
        let Resolution::Plan(plan) = resolve_ref(&item, &target, &mut names()) else {
            panic!("expected plan")
        };
        let RefAction::UploadSsh { remote_path, .. } = plan.action else {
            panic!("expected upload")
        };
        assert_eq!(remote_path, "/home/me/proj/.muxdock/upload/a.txt");
    }

    #[test]
    fn wsl_path_translates_to_mount() {
        let item = IngestItem::Path(PathBuf::from(r"C:\Users\me\a.png"));
        let target = DockTarget::Wsl {
            distro: "Ubuntu".into(),
        };
        let Resolution::Plan(plan) = resolve_ref(&item, &target, &mut names()) else {
            panic!("expected plan")
        };
        assert_eq!(plan.reference, "/mnt/c/Users/me/a.png");
        assert_eq!(plan.action, RefAction::None);
    }

    #[test]
    fn unsupported_target_is_unsupported() {
        let item = IngestItem::Path(PathBuf::from(r"C:\a"));
        assert_eq!(
            resolve_ref(&item, &DockTarget::Unsupported, &mut names()),
            Resolution::Unsupported
        );
    }

    #[test]
    fn name_collisions_get_seq_suffix() {
        let mut used = names();
        let a = IngestItem::Path(PathBuf::from(r"C:\1\dup.png"));
        let b = IngestItem::Path(PathBuf::from(r"C:\2\dup.png"));
        let target = DockTarget::Ssh {
            host_arg: "h".into(),
            port: None,
            project_path: "/p".into(),
        };
        let Resolution::Plan(p1) = resolve_ref(&a, &target, &mut used) else {
            panic!()
        };
        let Resolution::Plan(p2) = resolve_ref(&b, &target, &mut used) else {
            panic!()
        };
        assert_eq!(p1.reference, ".muxdock/upload/dup.png");
        assert_eq!(p2.reference, ".muxdock/upload/dup-1.png");
    }

    #[test]
    fn assemble_wraps_and_joins_with_spaces() {
        let refs = vec![
            ".muxdock/upload/a.png".to_string(),
            "/mnt/c/b.txt".to_string(),
        ];
        assert_eq!(
            assemble_inject_text(&refs),
            " @.muxdock/upload/a.png @/mnt/c/b.txt "
        );
    }

    #[test]
    fn assemble_skips_empty_references() {
        let refs = vec![String::new(), "x".to_string()];
        assert_eq!(assemble_inject_text(&refs), " @x ");
    }

    #[test]
    fn assemble_empty_when_no_refs() {
        assert_eq!(assemble_inject_text(&[]), "");
    }

    #[test]
    fn screenshot_name_includes_millis_and_seq() {
        assert_eq!(
            screenshot_name(1_700_000_000_000, 0),
            "muxdock-paste-1700000000000-0.png"
        );
    }

    #[test]
    fn split_ext_handles_multi_dot() {
        assert_eq!(split_ext("a.tar.gz"), ("a.tar".into(), "gz".into()));
        assert_eq!(split_ext("noext"), ("noext".into(), String::new()));
    }

    #[test]
    fn encode_rgba_png_rejects_wrong_size() {
        assert!(encode_rgba_png(2, 2, &[0u8; 8]).is_err());
    }

    #[test]
    fn encode_rgba_png_roundtrips_small_image() {
        let px = vec![255u8; 2 * 2 * 4];
        let png = encode_rgba_png(2, 2, &px).unwrap();
        // PNG magic bytes.
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    }
}
