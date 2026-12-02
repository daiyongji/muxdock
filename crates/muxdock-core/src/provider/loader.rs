use toml::Value;

use super::schema::{ApiMode, Provider};
use crate::profile::loader::LoadError;

#[derive(Default)]
pub struct LoadResult {
    pub providers: Vec<Provider>,
    pub errors: Vec<LoadError>,
}

#[must_use]
pub fn parse_providers(toml_text: &str) -> LoadResult {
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
    let Some(arr) = root.get("provider").and_then(Value::as_array) else {
        return out;
    };
    for entry in arr {
        let Some(tbl) = entry.as_table() else {
            continue;
        };
        out.providers
            .push(parse_provider_entry(tbl, &mut out.errors));
    }
    out
}

fn parse_api_mode(s: &str) -> ApiMode {
    match s {
        "anthropic" => ApiMode::Anthropic,
        "openai-compatible" => ApiMode::OpenAiCompatible,
        "bedrock" => ApiMode::Bedrock,
        "vertex" => ApiMode::Vertex,
        "github_copilot" => ApiMode::GitHubCopilot,
        _ => ApiMode::Custom,
    }
}

fn parse_provider_entry(tbl: &toml::value::Table, errors: &mut Vec<LoadError>) -> Provider {
    let id = opt_string(tbl, "id", errors).unwrap_or_default();
    if id.is_empty() {
        errors.push(LoadError {
            message: "provider requires a non-empty id".to_string(),
            line: 0,
            field: "provider.id".to_string(),
        });
    }
    let name = opt_string(tbl, "name", errors).unwrap_or_default();
    let notes = opt_string(tbl, "notes", errors).unwrap_or_default();
    let website = opt_string(tbl, "website", errors).unwrap_or_default();
    let api_mode =
        parse_api_mode(&opt_string(tbl, "kind", errors).unwrap_or_else(|| "anthropic".to_string()));
    let base_url = opt_string(tbl, "base_url", errors).unwrap_or_default();
    let models = opt_string_array(tbl, "models", errors);
    let default_model = opt_string(tbl, "default_model", errors).unwrap_or_default();
    let balance_unit = opt_string(tbl, "balance_unit", errors).unwrap_or_default();
    let balance_endpoint = opt_string(tbl, "balance_endpoint", errors).unwrap_or_default();

    // Collect unknown keys into `extra` for kind-specific fields (region, etc.)
    let known_keys = [
        "id",
        "name",
        "notes",
        "website",
        "kind",
        "base_url",
        "models",
        "default_model",
        "balance_unit",
        "balance_endpoint",
    ];
    let extra = tbl
        .iter()
        .filter(|(k, _)| !known_keys.contains(&k.as_str()))
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect();

    Provider {
        id,
        name,
        notes,
        website,
        api_mode,
        base_url,
        models,
        default_model,
        balance_unit,
        balance_endpoint,
        extra,
    }
}

fn opt_string(tbl: &toml::value::Table, key: &str, errors: &mut Vec<LoadError>) -> Option<String> {
    let node = tbl.get(key)?;
    node.as_str().map_or_else(
        || {
            errors.push(LoadError {
                message: "expected string".to_string(),
                line: 0,
                field: format!("provider.{key}"),
            });
            None
        },
        |s| Some(s.to_string()),
    )
}

fn opt_string_array(
    tbl: &toml::value::Table,
    key: &str,
    errors: &mut Vec<LoadError>,
) -> Vec<String> {
    let Some(node) = tbl.get(key) else {
        return Vec::new();
    };
    let Some(arr) = node.as_array() else {
        errors.push(LoadError {
            message: "expected array".to_string(),
            line: 0,
            field: format!("provider.{key}"),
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
                field: format!("provider.{key}[{i}]"),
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
    fn parses_minimal_provider() {
        let toml = r#"
[[provider]]
id = "test"
name = "Test Provider"
kind = "anthropic"
"#;
        let r = parse_providers(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        assert_eq!(r.providers.len(), 1);
        let p = &r.providers[0];
        assert_eq!(p.id, "test");
        assert_eq!(p.name, "Test Provider");
        assert_eq!(p.api_mode, ApiMode::Anthropic);
    }

    #[test]
    fn parses_full_provider() {
        let toml = r#"
[[provider]]
id = "relay"
name = "My Relay"
kind = "openai-compatible"
base_url = "https://api.example.com/v1"
models = ["gpt-4o", "claude-sonnet"]
default_model = "gpt-4o"
balance_unit = "points"
balance_endpoint = "https://api.example.com/v1/balance"
region = "us-east-1"
"#;
        let r = parse_providers(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        let p = &r.providers[0];
        assert_eq!(p.api_mode, ApiMode::OpenAiCompatible);
        assert_eq!(p.base_url, "https://api.example.com/v1");
        assert_eq!(p.models, vec!["gpt-4o", "claude-sonnet"]);
        assert_eq!(p.default_model, "gpt-4o");
        assert_eq!(p.balance_unit, "points");
        assert_eq!(p.balance_endpoint, "https://api.example.com/v1/balance");
        assert_eq!(p.extra.get("region").unwrap(), "us-east-1");
    }

    #[test]
    fn collects_errors_and_keeps_going() {
        let toml = r#"
[[provider]]
name = "No ID"
kind = "anthropic"

[[provider]]
id = "good"
name = "Good"
kind = "anthropic"
"#;
        let r = parse_providers(toml);
        assert_eq!(r.providers.len(), 2);
        assert!(!r.errors.is_empty());
    }

    #[test]
    fn empty_input_yields_empty_result() {
        let r = parse_providers("");
        assert!(r.providers.is_empty());
        assert!(r.errors.is_empty());
    }

    #[test]
    fn parses_github_copilot_kind() {
        let toml = r#"
[[provider]]
id = "github-copilot"
name = "GitHub Copilot"
kind = "github_copilot"
"#;
        let r = parse_providers(toml);
        assert!(r.errors.is_empty(), "errors = {:?}", r.errors);
        assert_eq!(r.providers[0].api_mode, ApiMode::GitHubCopilot);
    }
}
