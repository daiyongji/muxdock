//! Native identity follows exact process evidence, never cwd recency or titles.

use crate::protocol::{NativeTool, RunnerConfig};
use serde::Deserialize;
use std::{fs::File, io::Read, path::PathBuf};

#[derive(Default)]
pub struct NativeObserver {
    line: String,
    escape: Vec<u8>,
    in_paste: bool,
    blocked_id: Option<String>,
}

impl NativeObserver {
    pub fn input_rotates(&mut self, tool: Option<NativeTool>, bytes: &[u8]) -> bool {
        let mut rotates = false;
        for &byte in bytes {
            if !self.escape.is_empty() {
                self.escape.push(byte);
                if self.escape.len() == 2 && byte != b'[' && byte != b'O' {
                    self.escape.clear();
                } else if self.escape.len() >= 3 && (0x40..=0x7e).contains(&byte) {
                    if self.escape == b"\x1b[200~" {
                        self.in_paste = true;
                    }
                    if self.escape == b"\x1b[201~" {
                        self.in_paste = false;
                    }
                    self.escape.clear();
                } else if self.escape.len() > 32 {
                    self.escape.clear();
                }
                continue;
            }
            match byte {
                0x1b => self.escape.push(byte),
                b'\r' | b'\n' if !self.in_paste => {
                    rotates |= rotating_command(tool, &self.line);
                    self.line.clear();
                }
                0x08 | 0x7f => {
                    self.line.pop();
                }
                0x03 | 0x15 if !self.in_paste => self.line.clear(),
                byte if (byte.is_ascii_graphic() || byte == b' ' || byte == b'\n')
                    && self.line.len() < 4096 =>
                {
                    self.line.push(char::from(byte));
                }
                _ => {}
            }
        }
        rotates
    }

    pub fn invalidate(&mut self, current: Option<&str>) {
        if let Some(current) = current {
            self.blocked_id = Some(current.to_owned());
        }
    }

    pub fn observe_claude(
        &mut self,
        config: &RunnerConfig,
        pid: u32,
        started_at_ms: u64,
    ) -> Option<String> {
        if config.native_tool != Some(NativeTool::ClaudeCode) {
            return None;
        }
        let base = config
            .env
            .get("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
            .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))?;
        let mut bytes = Vec::new();
        File::open(base.join("sessions").join(format!("{pid}.json")))
            .ok()?
            .take(64 * 1024 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 64 * 1024 {
            return None;
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).ok()?;
        if manifest.pid != pid
            || manifest.updated_at_ms < started_at_ms
            || !valid_uuid(&manifest.session_id)
            || !PathBuf::from(&manifest.cwd).is_absolute()
            || std::fs::canonicalize(&manifest.cwd).ok()?
                != std::fs::canonicalize(&config.project_path).ok()?
            || self.blocked_id.as_ref() == Some(&manifest.session_id)
        {
            return None;
        }
        self.blocked_id = None;
        Some(manifest.session_id)
    }
}

#[derive(Deserialize)]
struct Manifest {
    pid: u32,
    #[serde(rename = "sessionId")]
    session_id: String,
    cwd: String,
    #[serde(rename = "updatedAt")]
    updated_at_ms: u64,
}

fn valid_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if [8, 13, 18, 23].contains(&index) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn rotating_command(tool: Option<NativeTool>, line: &str) -> bool {
    if tool.is_none() {
        return false;
    }
    let lowered = line.trim().to_ascii_lowercase();
    let mut parts = lowered.split_whitespace();
    let command = parts.next().unwrap_or_default();
    matches!(
        command,
        "/clear" | "/new" | "/resume" | "/fork" | "/sessions"
    ) || tool == Some(NativeTool::Codex) && matches!(command, "/cl" | "/cle" | "/clea")
        || command == "/context" && parts.next() == Some("clear")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_rotation_is_detected_across_input_frames_without_intercepting_paste() {
        let mut observer = NativeObserver::default();
        assert!(!observer.input_rotates(Some(NativeTool::Codex), b"/cl"));
        assert!(observer.input_rotates(Some(NativeTool::Codex), b"ear\r"));
        assert!(
            !observer.input_rotates(Some(NativeTool::ClaudeCode), b"\x1b[200~/clear\n\x1b[201~")
        );
        assert!(observer.input_rotates(Some(NativeTool::ClaudeCode), b"\r"));
        assert!(!observer.input_rotates(Some(NativeTool::ClaudeCode), b"\x0c"));
        assert!(!observer.input_rotates(Some(NativeTool::Codex), b"\x0c"));
    }

    #[test]
    fn claude_manifest_requires_exact_live_launch_and_does_not_restore_invalidated_id()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let sessions = directory.path().join("sessions");
        std::fs::create_dir(&sessions)?;
        let config = RunnerConfig {
            session_id: "session".into(),
            run_id: "0123456789abcdef0123456789abcdef".into(),
            project_id: "project".into(),
            project_path: directory.path().to_owned(),
            program: std::env::current_exe()?.to_string_lossy().into_owned(),
            args: vec![],
            env: std::collections::HashMap::from([(
                "CLAUDE_CONFIG_DIR".into(),
                directory.path().to_string_lossy().into_owned(),
            )]),
            cols: 80,
            rows: 24,
            ipc_secret: "0123456789abcdef0123456789abcdef".into(),
            native_session_id: None,
            native_tool: Some(NativeTool::ClaudeCode),
        };
        let old = "01234567-89ab-cdef-0123-456789abcdef";
        let new = "11234567-89ab-cdef-0123-456789abcdef";
        let save = |file_pid: u32, body_pid: u32, id: &str, updated: u64| -> std::io::Result<()> {
            std::fs::write(
                sessions.join(format!("{file_pid}.json")),
                serde_json::to_vec(&serde_json::json!({
                    "pid":body_pid,"sessionId":id,"cwd":config.project_path,"updatedAt":updated
                }))?,
            )
        };
        let mut observer = NativeObserver::default();
        save(99, 99, new, 3000)?;
        assert_eq!(observer.observe_claude(&config, 42, 1000), None);
        save(42, 99, old, 2000)?;
        assert_eq!(observer.observe_claude(&config, 42, 1000), None);
        save(42, 42, old, 999)?;
        assert_eq!(observer.observe_claude(&config, 42, 1000), None);
        save(42, 42, old, 2000)?;
        assert_eq!(
            observer.observe_claude(&config, 42, 1000).as_deref(),
            Some(old)
        );
        observer.invalidate(Some(old));
        save(42, 42, old, 3000)?;
        assert_eq!(observer.observe_claude(&config, 42, 1000), None);
        save(42, 42, new, 4000)?;
        assert_eq!(
            observer.observe_claude(&config, 42, 1000).as_deref(),
            Some(new)
        );
        Ok(())
    }
}
