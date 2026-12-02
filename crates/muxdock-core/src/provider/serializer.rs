use std::fmt::Write;

use super::schema::{ApiMode, Provider};

/// Serialize a slice of providers back to valid TOML with `[[provider]]`
/// array entries. Omits empty optional fields.
#[must_use]
pub fn serialize_providers(providers: &[Provider]) -> String {
    let mut out = String::new();
    for (i, p) in providers.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str("[[provider]]\n");
        let _ = writeln!(out, "id = {}", quote(&p.id));
        let _ = writeln!(out, "name = {}", quote(&p.name));
        if !p.notes.is_empty() {
            let _ = writeln!(out, "notes = {}", quote(&p.notes));
        }
        if !p.website.is_empty() {
            let _ = writeln!(out, "website = {}", quote(&p.website));
        }
        let _ = writeln!(out, "kind = {}", quote(api_mode_to_str(p.api_mode)));
        if !p.base_url.is_empty() {
            let _ = writeln!(out, "base_url = {}", quote(&p.base_url));
        }
        if !p.models.is_empty() {
            let items: Vec<String> = p.models.iter().map(|m| quote(m)).collect();
            let _ = writeln!(out, "models = [{}]", items.join(", "));
        }
        if !p.default_model.is_empty() {
            let _ = writeln!(out, "default_model = {}", quote(&p.default_model));
        }
        if !p.balance_unit.is_empty() {
            let _ = writeln!(out, "balance_unit = {}", quote(&p.balance_unit));
        }
        if !p.balance_endpoint.is_empty() {
            let _ = writeln!(out, "balance_endpoint = {}", quote(&p.balance_endpoint));
        }
        // Extra fields (sorted for deterministic output).
        let mut extras: Vec<(&String, &String)> = p.extra.iter().collect();
        extras.sort_by_key(|(k, _)| k.as_str());
        for (k, v) in extras {
            let _ = writeln!(out, "{k} = {}", quote(v));
        }
    }
    out
}

fn api_mode_to_str(api_mode: ApiMode) -> &'static str {
    match api_mode {
        ApiMode::Anthropic => "anthropic",
        ApiMode::OpenAiCompatible => "openai-compatible",
        ApiMode::Bedrock => "bedrock",
        ApiMode::Vertex => "vertex",
        ApiMode::GitHubCopilot => "github_copilot",
        ApiMode::Custom => "custom",
    }
}

/// TOML basic-string quoting: wrap in `"` and escape `\` and `"`.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn round_trip_minimal() {
        let providers = vec![Provider {
            id: "test".into(),
            name: "Test".into(),
            api_mode: ApiMode::Anthropic,
            ..Default::default()
        }];
        let toml = serialize_providers(&providers);
        assert!(toml.contains("[[provider]]"));
        assert!(toml.contains(r#"id = "test""#));
        assert!(toml.contains(r#"kind = "anthropic""#));
        // Should parse back
        let result = crate::provider::loader::parse_providers(&toml);
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        assert_eq!(result.providers.len(), 1);
        assert_eq!(result.providers[0].id, "test");
    }

    #[test]
    fn round_trip_full() {
        let mut extra = HashMap::new();
        extra.insert("region".into(), "us-east-1".into());
        let providers = vec![Provider {
            id: "relay".into(),
            name: "My Relay".into(),
            notes: String::new(),
            website: String::new(),
            api_mode: ApiMode::OpenAiCompatible,
            base_url: "https://api.example.com/v1".into(),
            models: vec!["gpt-4o".into(), "claude-sonnet".into()],
            default_model: "gpt-4o".into(),
            balance_unit: "points".into(),
            balance_endpoint: "https://api.example.com/v1/balance".into(),
            extra,
        }];
        let toml = serialize_providers(&providers);
        let result = crate::provider::loader::parse_providers(&toml);
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        let p = &result.providers[0];
        assert_eq!(p.id, "relay");
        assert_eq!(p.api_mode, ApiMode::OpenAiCompatible);
        assert_eq!(p.models, vec!["gpt-4o", "claude-sonnet"]);
        assert_eq!(p.extra.get("region").unwrap(), "us-east-1");
    }

    #[test]
    fn omits_empty_optional_fields() {
        let providers = vec![Provider {
            id: "bare".into(),
            name: "Bare".into(),
            api_mode: ApiMode::Custom,
            ..Default::default()
        }];
        let toml = serialize_providers(&providers);
        assert!(!toml.contains("base_url"));
        assert!(!toml.contains("balance_unit"));
        assert!(!toml.contains("balance_endpoint"));
        assert!(!toml.contains("models"));
        assert!(!toml.contains("default_model"));
    }

    #[test]
    fn round_trip_github_copilot() {
        let providers = vec![Provider {
            id: "github-copilot".into(),
            name: "GitHub Copilot".into(),
            api_mode: ApiMode::GitHubCopilot,
            base_url: "https://api.githubcopilot.com".into(),
            ..Default::default()
        }];
        let toml = serialize_providers(&providers);
        assert!(toml.contains(r#"kind = "github_copilot""#));
        let result = crate::provider::loader::parse_providers(&toml);
        assert!(result.errors.is_empty(), "errors: {:?}", result.errors);
        assert_eq!(result.providers[0].api_mode, ApiMode::GitHubCopilot);
    }
}
