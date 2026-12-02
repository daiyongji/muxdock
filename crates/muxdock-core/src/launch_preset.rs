//! Pure data model + mapping for pre-launch configuration presets (N19).
//!
//! A `LaunchPreset` is a named, tool-bound bundle of launch parameters
//! (model / permission-or-sandbox / effort / provider). Mapping to CLI flags
//! and provider env keys lives here; all I/O (keyring, file store) is in the
//! caller. See spec 2026-06-25-pre-launch-config-design.

use serde::{Deserialize, Serialize};

use crate::project_view::{AgentTool, ProjectTarget};

/// Claude Code permission mode (`--permission-mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaudePermissionMode {
    Default,
    AcceptEdits,
    Plan,
    /// Claude Code's "auto mode" (Shift+Tab cycle, v2.1.143+): auto-approves
    /// tool calls with background safety checks. `--permission-mode auto`.
    /// Distinct from `AcceptEdits` ("auto-accept edits").
    Auto,
    BypassPermissions,
}

/// Codex sandbox policy (`--sandbox`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodexSandbox {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

/// Codex reasoning effort (`-c model_reasoning_effort=...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffortLevel {
    Minimal,
    Low,
    Medium,
    High,
}

/// Tool-specific permission/sandbox setting. The modal shows the variant
/// matching the preset's tool; `OpenCode` presets carry `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PermissionSetting {
    Claude(ClaudePermissionMode),
    CodexSandbox(CodexSandbox),
}

/// A named, tool-bound launch preset.
///
/// All optional fields default to "tool default". `provider_id` references a `Provider` in the
/// pool (key stays in the keyring); it is honoured only for Local/WSL launches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchPreset {
    pub id: String,
    pub name: String,
    #[serde(with = "agent_serde")]
    pub tool: AgentTool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission: Option<PermissionSetting>,
    #[serde(default)]
    pub effort: Option<EffortLevel>,
    #[serde(default)]
    pub provider_id: Option<String>,
    /// User-typed launch environment variables (N19 follow-up). Applied for
    /// every target, including SSH (the user's way to configure a provider over
    /// SSH without sending a keyring key).
    #[serde(default)]
    pub env: Vec<(String, String)>,
}

/// What a per-row default binds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingScope {
    Project { id: String, name: String },
    Location { target: ProjectTarget, path: String },
}

/// Wire string for an agent tool (matches the launcher/recent-store form).
#[must_use]
pub fn agent_wire(tool: &AgentTool) -> &'static str {
    match tool {
        AgentTool::ClaudeCode => "claude",
        AgentTool::Codex => "codex",
        AgentTool::OpenCode => "opencode",
    }
}

/// Parse an agent wire string back to an `AgentTool`.
#[must_use]
pub fn agent_from_wire(s: &str) -> Option<AgentTool> {
    match s {
        "claude" => Some(AgentTool::ClaudeCode),
        "codex" => Some(AgentTool::Codex),
        "opencode" => Some(AgentTool::OpenCode),
        _ => None,
    }
}

/// Stable key for the per-row default-preset map. Encodes scope + target +
/// path + agent so each (row, agent) binds independently.
#[must_use]
pub fn binding_key(scope: &BindingScope, agent: &AgentTool) -> String {
    let wire = agent_wire(agent);
    match scope {
        BindingScope::Project { id, .. } => format!("proj-id|{id}|{wire}"),
        BindingScope::Location { target, path } => {
            let tag = match target {
                ProjectTarget::Local => "local".to_owned(),
                ProjectTarget::Wsl { distro } => format!("wsl:{distro}"),
                ProjectTarget::Ssh {
                    host,
                    port: Some(p),
                    ..
                } => format!("ssh:{host}:{p}"),
                ProjectTarget::Ssh {
                    host, port: None, ..
                } => format!("ssh:{host}"),
            };
            format!("loc|{tag}|{path}|{wire}")
        }
    }
}

/// Pre-catalog project binding key retained for read compatibility.
#[must_use]
pub fn legacy_project_binding_key(name: &str, agent: &AgentTool) -> String {
    format!("proj|{name}|{}", agent_wire(agent))
}

mod agent_serde {
    use super::{AgentTool, agent_from_wire, agent_wire};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(tool: &AgentTool, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(agent_wire(tool))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<AgentTool, D::Error> {
        let s = String::deserialize(d)?;
        agent_from_wire(&s).ok_or_else(|| serde::de::Error::custom(format!("unknown agent: {s}")))
    }
}

/// Which permission control a tool exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermKind {
    None,
    ClaudeMode,
    CodexSandbox,
}

/// Which fields the launch-config modal should show for `(tool, target)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldCaps {
    pub model: bool,
    pub permission: PermKind,
    pub effort: bool,
    pub provider: bool,
}

/// Capability gating: a pure function of tool + target.
///
/// `provider` is enabled only for Local/WSL — the API key never leaves the
/// machine, so SSH/Container launches rely on the remote's own auth.
#[must_use]
pub fn field_caps(tool: &AgentTool, target: &ProjectTarget) -> FieldCaps {
    let provider = matches!(target, ProjectTarget::Local | ProjectTarget::Wsl { .. });
    match tool {
        AgentTool::ClaudeCode => FieldCaps {
            model: true,
            permission: PermKind::ClaudeMode,
            effort: false,
            provider,
        },
        AgentTool::Codex => FieldCaps {
            model: true,
            permission: PermKind::CodexSandbox,
            effort: true,
            provider,
        },
        AgentTool::OpenCode => FieldCaps {
            model: true,
            permission: PermKind::None,
            effort: false,
            provider,
        },
    }
}

/// CLI flags from a preset's own fields (model/permission/effort/sandbox).
/// Provider is handled separately (needs a keyring lookup). Foreign or
/// unsupported settings for the tool are silently dropped.
#[must_use]
pub fn preset_argv(preset: &LaunchPreset, tool: &AgentTool) -> Vec<String> {
    let mut argv = Vec::new();
    if let Some(model) = &preset.model {
        argv.push("--model".to_owned());
        argv.push(model.clone());
    }
    match (tool, preset.permission) {
        (AgentTool::ClaudeCode, Some(PermissionSetting::Claude(m))) => {
            argv.push("--permission-mode".to_owned());
            argv.push(
                match m {
                    ClaudePermissionMode::Default => "default",
                    ClaudePermissionMode::AcceptEdits => "acceptEdits",
                    ClaudePermissionMode::Plan => "plan",
                    ClaudePermissionMode::Auto => "auto",
                    ClaudePermissionMode::BypassPermissions => "bypassPermissions",
                }
                .to_owned(),
            );
        }
        (AgentTool::Codex, Some(PermissionSetting::CodexSandbox(s))) => {
            argv.push("--sandbox".to_owned());
            argv.push(
                match s {
                    CodexSandbox::ReadOnly => "read-only",
                    CodexSandbox::WorkspaceWrite => "workspace-write",
                    CodexSandbox::DangerFullAccess => "danger-full-access",
                }
                .to_owned(),
            );
        }
        _ => {}
    }
    if let (AgentTool::Codex, Some(e)) = (tool, preset.effort) {
        argv.push("-c".to_owned());
        argv.push(format!(
            "model_reasoning_effort={}",
            match e {
                EffortLevel::Minimal => "minimal",
                EffortLevel::Low => "low",
                EffortLevel::Medium => "medium",
                EffortLevel::High => "high",
            }
        ));
    }
    argv
}

/// Provider env vars to inject for a tool.
///
/// Mirrors `AgentAdapter::inject_provider` keyed by `AgentTool`. Empty values
/// are skipped. Codex is best-effort (`OPENAI_*`); the full
/// `~/.codex/config.toml` provider block is out of scope.
#[must_use]
pub fn provider_env_keys(tool: &AgentTool, base_url: &str, api_key: &str) -> Vec<(String, String)> {
    let (key_var, url_var) = match tool {
        AgentTool::ClaudeCode => ("ANTHROPIC_API_KEY", "ANTHROPIC_BASE_URL"),
        AgentTool::OpenCode => ("ANTHROPIC_API_KEY", "OPENAI_BASE_URL"),
        AgentTool::Codex => ("OPENAI_API_KEY", "OPENAI_BASE_URL"),
    };
    let mut out = Vec::new();
    if !api_key.is_empty() {
        out.push((key_var.to_owned(), api_key.to_owned()));
    }
    if !base_url.is_empty() {
        out.push((url_var.to_owned(), base_url.to_owned()));
    }
    out
}

/// The provider id to apply, gated by `field_caps` (SSH/Container → `None`).
#[must_use]
pub fn resolve_provider_id<'a>(
    preset: &'a LaunchPreset,
    tool: &AgentTool,
    target: &ProjectTarget,
) -> Option<&'a str> {
    if field_caps(tool, target).provider {
        preset.provider_id.as_deref()
    } else {
        None
    }
}

/// Parse a multi-line `KEY=VALUE` block into ordered pairs.
///
/// Blank/whitespace lines and lines without `=` are skipped; key and value are
/// trimmed; a value may itself contain `=` (split on the first only). A matching
/// surrounding quote pair on the value is stripped (shell/.env convention) so a
/// pasted `KEY="https://host"` does not carry the literal `"` into the value (the
/// quotes were reaching e.g. `ANTHROPIC_BASE_URL`, producing the unparseable URL
/// `"https://host"/v1/messages`). Duplicate keys are kept in order (the launch
/// merge dedupes, first-wins).
#[must_use]
pub fn parse_env_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            let k = k.trim();
            if k.is_empty() {
                return None;
            }
            Some((k.to_owned(), strip_surrounding_quotes(v.trim()).to_owned()))
        })
        .collect()
}

/// Strip a single matching surrounding quote pair (`"…"` or `'…'`) from `v`.
///
/// Only fires when the first and last char are the *same* quote and the value
/// has at least two chars, so an unterminated (`"x`), mid-value (`a"b`), or lone
/// (`"`) quote is left untouched. Internal spacing inside the quotes is kept.
fn strip_surrounding_quotes(v: &str) -> &str {
    let mut chars = v.chars();
    if let (Some(first @ ('"' | '\'')), Some(last)) = (chars.next(), chars.next_back())
        && first == last
    {
        return &v[first.len_utf8()..v.len() - last.len_utf8()];
    }
    v
}

/// Inverse of [`parse_env_lines`] — render pairs as `KEY=VALUE` lines to seed
/// an editor from a saved preset.
#[must_use]
pub fn env_lines(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `(label, value)` launch-model choices for a tool.
///
/// `value == None` means "omit `--model`" (the tool's own default). The named
/// labels mirror Claude Code's `/model` menu. Shown when no provider overrides
/// the model list.
#[must_use]
pub fn model_choices(tool: &AgentTool) -> Vec<(&'static str, Option<&'static str>)> {
    match tool {
        AgentTool::ClaudeCode => vec![
            ("Default", None),
            ("Opus", Some("opus")),
            ("Sonnet", Some("sonnet")),
            ("Haiku", Some("haiku")),
        ],
        AgentTool::Codex => vec![("Default", None), ("gpt-5-codex", Some("gpt-5-codex"))],
        AgentTool::OpenCode => vec![
            ("Default", None),
            ("Opus", Some("claude-opus-4-8")),
            ("Sonnet", Some("claude-sonnet-4-6")),
        ],
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn sample() -> LaunchPreset {
        LaunchPreset {
            id: "opus-plan".to_owned(),
            name: "Opus · Plan".to_owned(),
            tool: AgentTool::ClaudeCode,
            model: Some("opus".to_owned()),
            permission: Some(PermissionSetting::Claude(ClaudePermissionMode::Plan)),
            effort: None,
            provider_id: Some("relay-cn".to_owned()),
            env: Vec::new(),
        }
    }

    #[test]
    fn round_trips_through_json() {
        let p = sample();
        let json = serde_json::to_string(&p).unwrap();
        assert!(
            json.contains("\"tool\":\"claude\""),
            "tool wire string: {json}"
        );
        let back: LaunchPreset = serde_json::from_str(&json).unwrap();
        assert_eq!(p, back);
    }

    #[test]
    fn missing_optional_fields_default_to_none() {
        // An older/minimal file with only id+name+tool must load.
        let json = r#"{"id":"m","name":"Minimal","tool":"codex"}"#;
        let p: LaunchPreset = serde_json::from_str(json).unwrap();
        assert_eq!(p.tool, AgentTool::Codex);
        assert!(
            p.model.is_none()
                && p.permission.is_none()
                && p.effort.is_none()
                && p.provider_id.is_none()
        );
    }

    #[test]
    fn agent_wire_round_trips() {
        for t in [AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode] {
            assert_eq!(agent_from_wire(agent_wire(&t)), Some(t));
        }
        assert_eq!(agent_from_wire("aider"), None);
    }

    #[test]
    fn caps_claude_local() {
        let c = field_caps(&AgentTool::ClaudeCode, &ProjectTarget::Local);
        assert!(c.model && c.provider && !c.effort);
        assert_eq!(c.permission, PermKind::ClaudeMode);
    }

    #[test]
    fn caps_codex_local_has_effort_and_sandbox() {
        let c = field_caps(&AgentTool::Codex, &ProjectTarget::Local);
        assert!(c.model && c.effort && c.provider);
        assert_eq!(c.permission, PermKind::CodexSandbox);
    }

    #[test]
    fn caps_opencode_is_model_and_provider_only() {
        let c = field_caps(&AgentTool::OpenCode, &ProjectTarget::Local);
        assert!(c.model && c.provider && !c.effort);
        assert_eq!(c.permission, PermKind::None);
    }

    #[test]
    fn caps_ssh_disables_provider_only() {
        let ssh = ProjectTarget::Ssh {
            host: "nova".into(),
            user: "me".into(),
            port: None,
        };
        let c = field_caps(&AgentTool::ClaudeCode, &ssh);
        assert!(!c.provider, "provider must be off over SSH");
        assert!(c.model, "model still applies over SSH");
        assert_eq!(c.permission, PermKind::ClaudeMode);
    }

    #[test]
    fn caps_wsl_keeps_provider() {
        let wsl = ProjectTarget::Wsl {
            distro: "Ubuntu".into(),
        };
        assert!(field_caps(&AgentTool::ClaudeCode, &wsl).provider);
    }

    #[test]
    fn binding_key_project() {
        let s = BindingScope::Project {
            id: "project-1".into(),
            name: "muxdock".into(),
        };
        assert_eq!(
            binding_key(&s, &AgentTool::Codex),
            "proj-id|project-1|codex"
        );
        assert_eq!(
            legacy_project_binding_key("muxdock", &AgentTool::Codex),
            "proj|muxdock|codex"
        );
    }

    #[test]
    fn binding_key_local_location() {
        let s = BindingScope::Location {
            target: ProjectTarget::Local,
            path: "/c/app".into(),
        };
        assert_eq!(
            binding_key(&s, &AgentTool::ClaudeCode),
            "loc|local|/c/app|claude"
        );
    }

    #[test]
    fn binding_key_ssh_includes_host_and_port() {
        let s = BindingScope::Location {
            target: ProjectTarget::Ssh {
                host: "nova".into(),
                user: "me".into(),
                port: Some(2222),
            },
            path: "/home/me/git/sl".into(),
        };
        assert_eq!(
            binding_key(&s, &AgentTool::ClaudeCode),
            "loc|ssh:nova:2222|/home/me/git/sl|claude"
        );
    }

    #[test]
    fn binding_key_ssh_default_port_omits_port() {
        let s = BindingScope::Location {
            target: ProjectTarget::Ssh {
                host: "nova".into(),
                user: "me".into(),
                port: None,
            },
            path: "/p".into(),
        };
        assert_eq!(
            binding_key(&s, &AgentTool::ClaudeCode),
            "loc|ssh:nova|/p|claude"
        );
    }

    #[test]
    fn binding_key_wsl_includes_distro() {
        let s = BindingScope::Location {
            target: ProjectTarget::Wsl {
                distro: "Ubuntu".into(),
            },
            path: "/mnt/c/app".into(),
        };
        assert_eq!(
            binding_key(&s, &AgentTool::OpenCode),
            "loc|wsl:Ubuntu|/mnt/c/app|opencode"
        );
    }

    fn preset(
        tool: AgentTool,
        model: Option<&str>,
        perm: Option<PermissionSetting>,
        effort: Option<EffortLevel>,
    ) -> LaunchPreset {
        LaunchPreset {
            id: "x".into(),
            name: "X".into(),
            tool,
            model: model.map(str::to_owned),
            permission: perm,
            effort,
            provider_id: None,
            env: Vec::new(),
        }
    }

    #[test]
    fn argv_claude_model_and_permission() {
        let p = preset(
            AgentTool::ClaudeCode,
            Some("opus"),
            Some(PermissionSetting::Claude(ClaudePermissionMode::Plan)),
            None,
        );
        assert_eq!(
            preset_argv(&p, &AgentTool::ClaudeCode),
            vec!["--model", "opus", "--permission-mode", "plan"]
        );
    }

    #[test]
    fn argv_claude_auto_permission_maps_to_auto() {
        let p = preset(
            AgentTool::ClaudeCode,
            None,
            Some(PermissionSetting::Claude(ClaudePermissionMode::Auto)),
            None,
        );
        assert_eq!(
            preset_argv(&p, &AgentTool::ClaudeCode),
            vec!["--permission-mode", "auto"]
        );
    }

    #[test]
    fn argv_codex_model_effort_sandbox() {
        let p = preset(
            AgentTool::Codex,
            Some("gpt-5-codex"),
            Some(PermissionSetting::CodexSandbox(
                CodexSandbox::WorkspaceWrite,
            )),
            Some(EffortLevel::High),
        );
        assert_eq!(
            preset_argv(&p, &AgentTool::Codex),
            vec![
                "--model",
                "gpt-5-codex",
                "--sandbox",
                "workspace-write",
                "-c",
                "model_reasoning_effort=high"
            ]
        );
    }

    #[test]
    fn argv_opencode_model_only_ignores_foreign_permission() {
        // A permission set on an OpenCode preset (shouldn't happen) is ignored.
        let p = preset(
            AgentTool::OpenCode,
            Some("anthropic/claude-sonnet-4-6"),
            Some(PermissionSetting::Claude(ClaudePermissionMode::Plan)),
            None,
        );
        assert_eq!(
            preset_argv(&p, &AgentTool::OpenCode),
            vec!["--model", "anthropic/claude-sonnet-4-6"]
        );
    }

    #[test]
    fn argv_empty_preset_is_empty() {
        let p = preset(AgentTool::ClaudeCode, None, None, None);
        assert!(preset_argv(&p, &AgentTool::ClaudeCode).is_empty());
    }

    #[test]
    fn argv_drops_mismatched_permission_variant() {
        // A CodexSandbox on a Claude preset emits no permission flag.
        let p = preset(
            AgentTool::ClaudeCode,
            None,
            Some(PermissionSetting::CodexSandbox(CodexSandbox::ReadOnly)),
            None,
        );
        assert!(preset_argv(&p, &AgentTool::ClaudeCode).is_empty());
    }

    #[test]
    fn provider_env_keys_per_tool() {
        assert_eq!(
            provider_env_keys(&AgentTool::ClaudeCode, "https://x", "sk-1"),
            vec![
                ("ANTHROPIC_API_KEY".into(), "sk-1".into()),
                ("ANTHROPIC_BASE_URL".into(), "https://x".into())
            ]
        );
        assert_eq!(
            provider_env_keys(&AgentTool::OpenCode, "https://x", "sk-1"),
            vec![
                ("ANTHROPIC_API_KEY".into(), "sk-1".into()),
                ("OPENAI_BASE_URL".into(), "https://x".into())
            ]
        );
        assert_eq!(
            provider_env_keys(&AgentTool::Codex, "https://x", "sk-1"),
            vec![
                ("OPENAI_API_KEY".into(), "sk-1".into()),
                ("OPENAI_BASE_URL".into(), "https://x".into())
            ]
        );
    }

    #[test]
    fn provider_env_keys_skips_empties() {
        assert!(provider_env_keys(&AgentTool::ClaudeCode, "", "").is_empty());
        assert_eq!(
            provider_env_keys(&AgentTool::ClaudeCode, "", "sk-1"),
            vec![("ANTHROPIC_API_KEY".into(), "sk-1".into())]
        );
    }

    #[test]
    fn resolve_provider_id_dropped_for_ssh() {
        let mut p = preset(AgentTool::ClaudeCode, None, None, None);
        p.provider_id = Some("relay-cn".into());
        let ssh = ProjectTarget::Ssh {
            host: "nova".into(),
            user: "m".into(),
            port: None,
        };
        assert_eq!(resolve_provider_id(&p, &AgentTool::ClaudeCode, &ssh), None);
        assert_eq!(
            resolve_provider_id(&p, &AgentTool::ClaudeCode, &ProjectTarget::Local),
            Some("relay-cn")
        );
    }

    #[test]
    fn parse_env_lines_basic_and_edge_cases() {
        // "# not kv" (no '='), "=noval" (empty key), "ONLY_KEY" (no '=') are skipped.
        let txt = "  FOO = bar \n\n# not kv\nBAZ=qux=zap\n=noval\nONLY_KEY\nA=";
        let got = parse_env_lines(txt);
        assert_eq!(
            got,
            vec![
                ("FOO".to_owned(), "bar".to_owned()),
                ("BAZ".to_owned(), "qux=zap".to_owned()),
                ("A".to_owned(), String::new()),
            ]
        );
    }

    #[test]
    fn parse_env_lines_strips_surrounding_quotes() {
        // Users type shell/.env-style quoted values; a matching surrounding quote
        // pair must NOT leak into the value — else ANTHROPIC_BASE_URL="https://h"
        // yields the literal-quoted URL `"https://h"/v1/messages?beta=true`, which
        // fails to parse (the reported bug).
        let txt = "ANTHROPIC_BASE_URL=\"https://proxy.example.com:6613\"\nTOK='sk-abc'\nBARE=plain\nEMPTY=\"\"\nSPACED = \"v\"";
        let got = parse_env_lines(txt);
        assert_eq!(
            got,
            vec![
                (
                    "ANTHROPIC_BASE_URL".to_owned(),
                    "https://proxy.example.com:6613".to_owned()
                ),
                ("TOK".to_owned(), "sk-abc".to_owned()),
                ("BARE".to_owned(), "plain".to_owned()),
                ("EMPTY".to_owned(), String::new()),
                ("SPACED".to_owned(), "v".to_owned()),
            ]
        );
    }

    #[test]
    fn parse_env_lines_keeps_unbalanced_and_inner_quotes() {
        // Only a *matching* surrounding pair is peeled: an unterminated quote, a
        // mid-value quote, and a lone quote char are all preserved verbatim.
        let txt = "A=\"unterminated\nB=mid\"dle\nC=\"\nD='x\"";
        let got = parse_env_lines(txt);
        assert_eq!(
            got,
            vec![
                ("A".to_owned(), "\"unterminated".to_owned()),
                ("B".to_owned(), "mid\"dle".to_owned()),
                ("C".to_owned(), "\"".to_owned()),
                ("D".to_owned(), "'x\"".to_owned()),
            ]
        );
    }

    #[test]
    fn env_lines_round_trips() {
        let pairs = vec![
            ("ANTHROPIC_BASE_URL".to_owned(), "https://r".to_owned()),
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), "sk-x".to_owned()),
        ];
        assert_eq!(parse_env_lines(&env_lines(&pairs)), pairs);
    }

    #[test]
    fn model_choices_default_first_and_none() {
        for t in &[AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode] {
            let c = model_choices(t);
            assert_eq!(c[0], ("Default", None), "{t:?} first must be Default→None");
        }
        let claude = model_choices(&AgentTool::ClaudeCode);
        assert_eq!(claude.len(), 4);
        assert_eq!(claude[1], ("Opus", Some("opus")));
    }

    #[test]
    fn preset_env_defaults_empty_and_round_trips() {
        let json = r#"{"id":"a","name":"A","tool":"claude"}"#;
        let p: LaunchPreset = serde_json::from_str(json).unwrap();
        assert!(p.env.is_empty(), "missing env defaults empty");
        let mut p2 = p;
        p2.env = vec![("K".into(), "V".into())];
        let back: LaunchPreset =
            serde_json::from_str(&serde_json::to_string(&p2).unwrap()).unwrap();
        assert_eq!(back.env, p2.env);
    }
}
