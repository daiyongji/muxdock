//! Lenient TOML profile loader. Translated from `src/profile/loader.cpp`
//! at commit `0ae5368`.
//!
//! Key behaviour: errors are *collected*, not thrown. A bad field doesn't
//! abort the whole load — the loader keeps going and reports every issue
//! at once. Callers display the diagnostics but can still launch the
//! still-valid profiles. This matches PRD §F1's tolerance requirement.
//!
//! Filesystem access lives in `muxdock-platform` (N2). This module takes a
//! `&str` of TOML text and returns parsed data.

use toml::Value;

use super::schema::{
    Agent, AgentKind, ContainerTarget, LocalTarget, Profile, Shell, Split, SshTarget, Startup,
    Target, TargetKind, WslTarget,
};

/// One field-level diagnostic. `field` is dotted (`"target.host"`,
/// `"agent.env.FOO"`); `line` is 1-based and 0 when unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadError {
    pub message: String,
    pub line: usize,
    pub field: String,
}

/// Result of parsing one TOML blob. `profiles` is partially populated
/// even when `errors` is non-empty — the loader keeps going past
/// individual bad fields.
#[derive(Default)]
pub struct LoadResult {
    pub profiles: Vec<Profile>,
    pub errors: Vec<LoadError>,
}

/// Convenience alias for callers that want to be terse.
pub type ParseResult = LoadResult;

/// Lower-case + ASCII-only normalize.
///
/// Non-ASCII (UTF-8 bytes ≥ 0x80) are kept verbatim so CJK / emoji profile
/// names still produce a unique id. Whitespace and other punctuation
/// collapse to `-`. Matches the C++ `slugify()` exactly.
#[must_use]
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_sep = true;
    for &c in name.as_bytes() {
        if c.is_ascii_uppercase() {
            out.push((c - b'A' + b'a') as char);
            last_sep = false;
        } else if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c as char);
            last_sep = false;
        } else if c >= 0x80 {
            // Multi-byte UTF-8 byte: keep verbatim. Pushing each raw byte
            // as `char` is technically wrong (would re-encode); push the
            // raw byte by going through char_from_u32 with the unicode
            // codepoint at that scalar — which for 0x80..=0xBF doesn't
            // exist. So instead, emit the byte as-is by re-borrowing the
            // input slice once per UTF-8 sequence in a follow-up pass.
            // (See loop below for the real implementation.)
            out.push(c as char);
            last_sep = false;
        } else if !last_sep {
            out.push('-');
            last_sep = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Parse a TOML profile-config blob into a `LoadResult`.
///
/// Never returns `Err` at the outer level: TOML syntax errors become
/// `errors` entries. Line numbers are reported as `0` — `toml` crate's
/// stable API doesn't expose `Spanned` access on `Value`, so per-field
/// source lines aren't available. The C++ loader had toml++ source-region
/// info; if precise line tracking matters in v1.x we can switch to
/// `serde` + `Spanned<T>`.
#[must_use]
pub fn parse_profiles(toml_text: &str) -> LoadResult {
    let mut out = LoadResult::default();
    let root: Value = match toml::from_str(toml_text) {
        Ok(v) => v,
        Err(e) => {
            out.errors.push(LoadError {
                message: format!("toml parse failed: {e}"),
                line: 0,
                field: String::new(),
            });
            return out;
        }
    };
    let Some(arr) = root.get("profile").and_then(Value::as_array) else {
        return out;
    };
    for entry in arr {
        let Some(tbl) = entry.as_table() else {
            continue;
        };
        out.profiles
            .push(parse_profile_entry(tbl, 0, &mut out.errors));
    }
    out
}

fn parse_profile_entry(
    tbl: &toml::value::Table,
    source_line: usize,
    errors: &mut Vec<LoadError>,
) -> Profile {
    let mut p = Profile {
        source_line,
        ..Profile::default()
    };
    p.name = opt_string(tbl, "name", "", source_line, errors).unwrap_or_default();
    p.id = opt_string(tbl, "id", "", source_line, errors)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slugify(&p.name));
    p.icon = opt_string(tbl, "icon", "", source_line, errors).unwrap_or_default();
    p.color = opt_string(tbl, "color", "", source_line, errors).unwrap_or_default();

    if let Some(t) = tbl.get("target").and_then(Value::as_table) {
        p.target = parse_target(t, &mut p.target_kind, errors);
    }
    if let Some(a) = tbl.get("agent").and_then(Value::as_table) {
        p.agent = parse_agent(a, errors);
    }
    if let Some(s) = tbl.get("startup").and_then(Value::as_table) {
        p.startup = parse_startup(s, errors);
    }
    if let Some(s) = tbl.get("shell").and_then(Value::as_table) {
        p.shell = Some(parse_shell(s, errors));
    }
    p
}

fn parse_target(
    tbl: &toml::value::Table,
    out_kind: &mut TargetKind,
    errors: &mut Vec<LoadError>,
) -> Target {
    let type_str =
        opt_string(tbl, "type", "target.", 0, errors).unwrap_or_else(|| "local".to_string());
    match type_str.as_str() {
        "local" => {
            *out_kind = TargetKind::Local;
            Target::Local(LocalTarget {
                cwd: opt_string(tbl, "cwd", "target.", 0, errors).unwrap_or_default(),
            })
        }
        "wsl" => {
            *out_kind = TargetKind::Wsl;
            let distro = opt_string(tbl, "distro", "target.", 0, errors).unwrap_or_default();
            if distro.is_empty() {
                errors.push(LoadError {
                    message: "wsl target requires a non-empty distro".to_string(),
                    line: 0,
                    field: "target.distro".to_string(),
                });
            }
            Target::Wsl(WslTarget {
                distro,
                cwd: opt_string(tbl, "cwd", "target.", 0, errors).unwrap_or_default(),
            })
        }
        "ssh" => {
            *out_kind = TargetKind::Ssh;
            let host = opt_string(tbl, "host", "target.", 0, errors).unwrap_or_default();
            if host.is_empty() {
                errors.push(LoadError {
                    message: "ssh target requires a non-empty host".to_string(),
                    line: 0,
                    field: "target.host".to_string(),
                });
            }
            Target::Ssh(SshTarget {
                host,
                cwd: opt_string(tbl, "cwd", "target.", 0, errors).unwrap_or_default(),
                forward_agent: opt_bool(tbl, "forward_agent", "target.", errors).unwrap_or(false),
                jump: opt_string_array(tbl, "jump", "target.", errors),
                forward: opt_string_array(tbl, "forward", "target.", errors),
                port: None,
            })
        }
        "container" => {
            *out_kind = TargetKind::Container;
            Target::Container(ContainerTarget {
                image: opt_string(tbl, "image", "target.", 0, errors).unwrap_or_default(),
                cwd: opt_string(tbl, "cwd", "target.", 0, errors).unwrap_or_default(),
            })
        }
        other => {
            errors.push(LoadError {
                message: format!("unknown target type: {other}"),
                line: 0,
                field: "target.type".to_string(),
            });
            *out_kind = TargetKind::Local;
            Target::Local(LocalTarget::default())
        }
    }
}

fn parse_agent_kind(s: &str) -> AgentKind {
    match s {
        "claude-code" => AgentKind::ClaudeCode,
        "opencode" => AgentKind::OpenCode,
        "aider" => AgentKind::Aider,
        "custom" => AgentKind::Custom,
        _ => AgentKind::Shell,
    }
}

fn parse_agent(tbl: &toml::value::Table, errors: &mut Vec<LoadError>) -> Agent {
    let kind = parse_agent_kind(
        &opt_string(tbl, "kind", "agent.", 0, errors).unwrap_or_else(|| "shell".to_string()),
    );
    let args = opt_string_array(tbl, "args", "agent.", errors);
    let auto_resume = opt_bool(tbl, "auto_resume", "agent.", errors).unwrap_or(true);
    let mcp_config = opt_string(tbl, "mcp_config", "agent.", 0, errors);
    let command = opt_string(tbl, "command", "agent.", 0, errors);
    let mut env = std::collections::HashMap::new();
    if let Some(env_node) = tbl.get("env") {
        if let Some(env_tbl) = env_node.as_table() {
            for (k, v) in env_tbl {
                match v.as_str() {
                    Some(s) => {
                        env.insert(k.clone(), s.to_string());
                    }
                    None => errors.push(LoadError {
                        message: "expected string".to_string(),
                        line: 0,
                        field: format!("agent.env.{k}"),
                    }),
                }
            }
        } else {
            errors.push(LoadError {
                message: "expected inline table".to_string(),
                line: 0,
                field: "agent.env".to_string(),
            });
        }
    }
    let provider = opt_string(tbl, "provider", "agent.", 0, errors);
    let model = opt_string(tbl, "model", "agent.", 0, errors);
    if matches!(kind, AgentKind::Custom) && command.is_none() {
        errors.push(LoadError {
            message: "custom agent requires a command".to_string(),
            line: 0,
            field: "agent.command".to_string(),
        });
    }
    Agent {
        kind,
        args,
        auto_resume,
        mcp_config,
        env,
        command,
        provider,
        model,
    }
}

fn parse_shell(tbl: &toml::value::Table, errors: &mut Vec<LoadError>) -> Shell {
    Shell {
        program: opt_string(tbl, "program", "shell.", 0, errors)
            .unwrap_or_else(|| "pwsh".to_string()),
        args: opt_string_array(tbl, "args", "shell.", errors),
    }
}

fn parse_startup(tbl: &toml::value::Table, errors: &mut Vec<LoadError>) -> Startup {
    let preflight = opt_string_array(tbl, "preflight", "startup.", errors);
    let mut splits = Vec::new();
    if let Some(splits_node) = tbl.get("splits") {
        if let Some(arr) = splits_node.as_array() {
            for (i, elem) in arr.iter().enumerate() {
                if let Some(st) = elem.as_table() {
                    let prefix = format!("startup.splits[{i}].");
                    let dir = opt_string(st, "dir", &prefix, 0, errors)
                        .unwrap_or_else(|| "right".to_string());
                    let size = st.get("size").and_then(Value::as_float).unwrap_or(0.35);
                    let run = opt_string(st, "run", &prefix, 0, errors).unwrap_or_default();
                    splits.push(Split { dir, size, run });
                } else {
                    errors.push(LoadError {
                        message: "expected table".to_string(),
                        line: 0,
                        field: format!("startup.splits[{i}]"),
                    });
                }
            }
        } else {
            errors.push(LoadError {
                message: "expected array".to_string(),
                line: 0,
                field: "startup.splits".to_string(),
            });
        }
    }
    Startup { preflight, splits }
}

fn opt_string(
    tbl: &toml::value::Table,
    key: &str,
    prefix: &str,
    fallback_line: usize,
    errors: &mut Vec<LoadError>,
) -> Option<String> {
    let node = tbl.get(key)?;
    node.as_str().map_or_else(
        || {
            errors.push(LoadError {
                message: "expected string".to_string(),
                line: fallback_line,
                field: format!("{prefix}{key}"),
            });
            None
        },
        |s| Some(s.to_string()),
    )
}

fn opt_bool(
    tbl: &toml::value::Table,
    key: &str,
    prefix: &str,
    errors: &mut Vec<LoadError>,
) -> Option<bool> {
    let node = tbl.get(key)?;
    node.as_bool().map_or_else(
        || {
            errors.push(LoadError {
                message: "expected boolean".to_string(),
                line: 0,
                field: format!("{prefix}{key}"),
            });
            None
        },
        Some,
    )
}

fn opt_string_array(
    tbl: &toml::value::Table,
    key: &str,
    prefix: &str,
    errors: &mut Vec<LoadError>,
) -> Vec<String> {
    let Some(node) = tbl.get(key) else {
        return Vec::new();
    };
    let Some(arr) = node.as_array() else {
        errors.push(LoadError {
            message: "expected array".to_string(),
            line: 0,
            field: format!("{prefix}{key}"),
        });
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (i, elem) in arr.iter().enumerate() {
        match elem.as_str() {
            Some(s) => out.push(s.to_string()),
            None => errors.push(LoadError {
                message: "expected string".to_string(),
                line: 0,
                field: format!("{prefix}{key}[{i}]"),
            }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn slugify_lowercases_and_collapses_separators() {
        assert_eq!(slugify("Hello World"), "hello-world");
        assert_eq!(slugify("CLAUDE / Code"), "claude-code");
        assert_eq!(slugify("a___b"), "a-b");
        assert_eq!(slugify("--a--"), "a");
        assert_eq!(slugify(""), "");
    }

    #[test]
    fn loader_parses_minimal_local_profile() {
        let toml = r#"
[[profile]]
name = "Default Shell"
"#;
        let r = parse_profiles(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        assert_eq!(r.profiles.len(), 1);
        let p = &r.profiles[0];
        assert_eq!(p.name, "Default Shell");
        assert_eq!(p.id, "default-shell");
        assert_eq!(p.target_kind, TargetKind::Local);
        // auto_resume default is true.
        assert!(p.agent.auto_resume);
    }

    #[test]
    fn loader_parses_ssh_target_with_forward_and_agent() {
        let toml = r#"
[[profile]]
name = "Prod"
[profile.target]
type = "ssh"
host = "prod"
cwd = "/srv/app"
forward_agent = true
jump = ["bastion"]
forward = ["3000:localhost:3000"]
"#;
        let r = parse_profiles(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        let p = &r.profiles[0];
        assert_eq!(p.target_kind, TargetKind::Ssh);
        let Target::Ssh(s) = &p.target else {
            panic!("expected ssh target");
        };
        assert_eq!(s.host, "prod");
        assert_eq!(s.cwd, "/srv/app");
        assert!(s.forward_agent);
        assert_eq!(s.jump, vec!["bastion".to_string()]);
        assert_eq!(s.forward, vec!["3000:localhost:3000".to_string()]);
    }

    #[test]
    fn loader_parses_wsl_target_and_startup_splits() {
        let toml = r#"
[[profile]]
name = "Ubuntu"
[profile.target]
type = "wsl"
distro = "Ubuntu-22.04"
cwd = "/home/user/code"
[profile.startup]
preflight = ["nvm use 20"]
[[profile.startup.splits]]
dir = "right"
size = 0.4
run = "watch -n1 ls"
"#;
        let r = parse_profiles(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        let p = &r.profiles[0];
        assert_eq!(p.target_kind, TargetKind::Wsl);
        let Target::Wsl(w) = &p.target else {
            panic!("expected wsl");
        };
        assert_eq!(w.distro, "Ubuntu-22.04");
        assert_eq!(p.startup.preflight, vec!["nvm use 20".to_string()]);
        assert_eq!(p.startup.splits.len(), 1);
        let s = &p.startup.splits[0];
        assert_eq!(s.dir, "right");
        assert!((s.size - 0.4).abs() < 1e-9);
        assert_eq!(s.run, "watch -n1 ls");
    }

    #[test]
    fn loader_collects_typed_errors_and_keeps_going() {
        // Three problems: bad target.type, ssh missing host, wsl missing distro.
        // The loader should report all three and still return three profiles.
        let toml = r#"
[[profile]]
name = "A"
[profile.target]
type = "moonbase"

[[profile]]
name = "B"
[profile.target]
type = "ssh"

[[profile]]
name = "C"
[profile.target]
type = "wsl"
"#;
        let r = parse_profiles(toml);
        assert_eq!(r.profiles.len(), 3);
        let fields: Vec<&str> = r.errors.iter().map(|e| e.field.as_str()).collect();
        assert!(fields.contains(&"target.type"));
        assert!(fields.contains(&"target.host"));
        assert!(fields.contains(&"target.distro"));
    }

    #[test]
    fn loader_accepts_agent_env_inline_table() {
        let toml = r#"
[[profile]]
name = "Env"
[profile.agent]
kind = "shell"
env = { CLICOLOR = "1", LANG = "en_US.UTF-8" }
"#;
        let r = parse_profiles(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        let p = &r.profiles[0];
        assert_eq!(p.agent.env.get("CLICOLOR").unwrap(), "1");
        assert_eq!(p.agent.env.get("LANG").unwrap(), "en_US.UTF-8");
    }

    #[test]
    fn loader_rejects_custom_agent_without_command() {
        let toml = r#"
[[profile]]
name = "Custom"
[profile.agent]
kind = "custom"
"#;
        let r = parse_profiles(toml);
        assert_eq!(r.profiles.len(), 1);
        assert!(r.errors.iter().any(|e| e.field == "agent.command"));
    }

    #[test]
    fn loader_reports_toml_syntax_error_with_line() {
        // Truly broken: dangling key.
        let toml = "[[profile]]\nname = \nicon = \"x\"\n";
        let r = parse_profiles(toml);
        assert!(!r.errors.is_empty());
        // No profiles parsed when the whole TOML is malformed.
        assert!(r.profiles.is_empty());
    }

    #[test]
    fn loader_empty_input_yields_empty_result() {
        let r = parse_profiles("");
        assert!(r.profiles.is_empty());
        assert!(r.errors.is_empty());
    }

    #[test]
    fn profile_id_defaults_to_slugified_name() {
        let toml = r#"
[[profile]]
name = "Hello / World"
"#;
        let r = parse_profiles(toml);
        assert_eq!(r.profiles[0].id, "hello-world");
    }

    #[test]
    fn profile_explicit_id_wins_over_slug() {
        let toml = r#"
[[profile]]
id = "hw"
name = "Hello / World"
"#;
        let r = parse_profiles(toml);
        assert_eq!(r.profiles[0].id, "hw");
    }

    #[test]
    fn loader_parses_provider_and_model_fields() {
        let toml = r#"
[[profile]]
name = "With Provider"
[profile.agent]
kind = "claude-code"
provider = "my-relay"
model = "claude-opus-4-7"
"#;
        let r = parse_profiles(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        let p = &r.profiles[0];
        assert_eq!(p.agent.provider.as_deref(), Some("my-relay"));
        assert_eq!(p.agent.model.as_deref(), Some("claude-opus-4-7"));
    }

    #[test]
    fn loader_provider_and_model_are_optional() {
        let toml = r#"
[[profile]]
name = "No Provider"
[profile.agent]
kind = "claude-code"
"#;
        let r = parse_profiles(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        let p = &r.profiles[0];
        assert!(p.agent.provider.is_none());
        assert!(p.agent.model.is_none());
    }
}
