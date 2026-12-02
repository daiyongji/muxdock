use std::time::SystemTime;

use super::schema::{ApiMode, Provider};

#[derive(Clone, Debug)]
pub struct BalanceInfo {
    pub total: Option<f64>,
    pub remaining: Option<f64>,
    pub unit: String,
    pub last_updated: SystemTime,
}

#[derive(Clone, Debug)]
pub enum BalanceError {
    NotSupported,
    NoApiKey,
    NetworkError(String),
    AuthError(String),
    ParseError(String),
}

impl std::fmt::Display for BalanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSupported => write!(f, "balance query not supported"),
            Self::NoApiKey => write!(f, "no API key configured"),
            Self::NetworkError(s) => write!(f, "network error: {s}"),
            Self::AuthError(s) => write!(f, "auth error: {s}"),
            Self::ParseError(s) => write!(f, "parse error: {s}"),
        }
    }
}

/// Determine the balance endpoint for a provider. Returns `None` if
/// balance querying is not supported for this provider.
#[must_use]
pub fn balance_endpoint(provider: &Provider) -> Option<String> {
    if !provider.balance_endpoint.is_empty() {
        return Some(provider.balance_endpoint.clone());
    }
    match provider.api_mode {
        ApiMode::OpenAiCompatible => {
            if provider.base_url.is_empty() {
                return None;
            }
            let base = provider.base_url.trim_end_matches('/');
            Some(format!("{base}/dashboard/billing/usage"))
        }
        ApiMode::Anthropic
        | ApiMode::Bedrock
        | ApiMode::Vertex
        | ApiMode::GitHubCopilot
        | ApiMode::Custom => None,
    }
}

/// Fetch balance from a provider. This is a blocking HTTP call — callers
/// should run it in an async task or background thread.
///
/// Only available when the `balance` feature is enabled.
///
/// # Errors
///
/// Returns `BalanceError::NoApiKey` if `api_key` is empty.
/// Returns `BalanceError::NotSupported` if the provider has no balance endpoint.
/// Returns `BalanceError::NetworkError` on HTTP transport failures.
/// Returns `BalanceError::AuthError` on 401/403 responses.
/// Returns `BalanceError::ParseError` if the response body cannot be parsed.
#[cfg(feature = "balance")]
pub fn fetch_balance(provider: &Provider, api_key: &str) -> Result<BalanceInfo, BalanceError> {
    if api_key.is_empty() {
        return Err(BalanceError::NoApiKey);
    }
    let endpoint = balance_endpoint(provider).ok_or(BalanceError::NotSupported)?;

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| BalanceError::NetworkError(e.to_string()))?;

    let resp = client
        .get(&endpoint)
        .header("Authorization", format!("Bearer {api_key}"))
        .send()
        .map_err(|e| BalanceError::NetworkError(e.to_string()))?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        || resp.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(BalanceError::AuthError(format!("HTTP {}", resp.status())));
    }

    if !resp.status().is_success() {
        return Err(BalanceError::NetworkError(format!(
            "HTTP {}",
            resp.status()
        )));
    }

    let body = resp
        .text()
        .map_err(|e| BalanceError::ParseError(e.to_string()))?;

    parse_balance_response(&body, &provider.balance_unit)
}

/// Try multiple known response schemas to extract balance info.
#[cfg(feature = "balance")]
fn parse_balance_response(body: &str, unit: &str) -> Result<BalanceInfo, BalanceError> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|e| BalanceError::ParseError(e.to_string()))?;

    // Unwrap `{ "data": { ... } }` wrapper if present.
    let obj = json
        .get("data")
        .and_then(|v| v.as_object())
        .or_else(|| json.as_object())
        .ok_or_else(|| BalanceError::ParseError("response is not an object".to_string()))?;

    // Schema 1: { "total": N, "remaining": N }
    if let (Some(total), Some(remaining)) = (
        obj.get("total").and_then(serde_json::Value::as_f64),
        obj.get("remaining").and_then(serde_json::Value::as_f64),
    ) {
        return Ok(BalanceInfo {
            total: Some(total),
            remaining: Some(remaining),
            unit: unit.to_string(),
            last_updated: SystemTime::now(),
        });
    }

    // Schema 2: { "total_granted": N, "total_used": N }
    if let (Some(granted), Some(used)) = (
        obj.get("total_granted").and_then(serde_json::Value::as_f64),
        obj.get("total_used").and_then(serde_json::Value::as_f64),
    ) {
        return Ok(BalanceInfo {
            total: Some(granted),
            remaining: Some(granted - used),
            unit: unit.to_string(),
            last_updated: SystemTime::now(),
        });
    }

    // Schema 3: { "balance": N } (remaining only)
    if let Some(balance) = obj.get("balance").and_then(serde_json::Value::as_f64) {
        return Ok(BalanceInfo {
            total: None,
            remaining: Some(balance),
            unit: unit.to_string(),
            last_updated: SystemTime::now(),
        });
    }

    Err(BalanceError::ParseError(format!(
        "unrecognized response schema: {body}"
    )))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn provider(api_mode: ApiMode, base_url: &str, endpoint: &str) -> Provider {
        Provider {
            id: "test".into(),
            name: "Test".into(),
            api_mode,
            base_url: base_url.into(),
            balance_endpoint: endpoint.into(),
            balance_unit: "$".into(),
            ..Provider::default()
        }
    }

    #[test]
    fn balance_endpoint_uses_explicit_override() {
        let p = provider(ApiMode::Anthropic, "", "https://custom.example.com/balance");
        assert_eq!(
            balance_endpoint(&p),
            Some("https://custom.example.com/balance".to_string())
        );
    }

    #[test]
    fn balance_endpoint_derives_from_base_url_for_openai_compatible() {
        let p = provider(ApiMode::OpenAiCompatible, "https://api.relay.com/v1", "");
        assert_eq!(
            balance_endpoint(&p),
            Some("https://api.relay.com/v1/dashboard/billing/usage".to_string())
        );
    }

    #[test]
    fn balance_endpoint_returns_none_for_anthropic_without_override() {
        let p = provider(ApiMode::Anthropic, "https://api.anthropic.com", "");
        assert!(balance_endpoint(&p).is_none());
    }

    #[test]
    fn balance_endpoint_returns_none_for_bedrock() {
        let p = provider(ApiMode::Bedrock, "", "");
        assert!(balance_endpoint(&p).is_none());
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_balance_schema_1_total_remaining() {
        let body = r#"{"total": 100.0, "remaining": 62.5}"#;
        let info = parse_balance_response(body, "$").unwrap();
        assert_eq!(info.total, Some(100.0));
        assert_eq!(info.remaining, Some(62.5));
        assert_eq!(info.unit, "$");
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_balance_schema_2_granted_used() {
        let body = r#"{"total_granted": 50.0, "total_used": 12.5}"#;
        let info = parse_balance_response(body, "tokens").unwrap();
        assert_eq!(info.total, Some(50.0));
        assert_eq!(info.remaining, Some(37.5));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_balance_schema_3_balance_only() {
        let body = r#"{"balance": 42.0}"#;
        let info = parse_balance_response(body, "pts").unwrap();
        assert!(info.total.is_none());
        assert_eq!(info.remaining, Some(42.0));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_balance_wrapped_in_data() {
        let body = r#"{"data": {"total": 200.0, "remaining": 150.0}}"#;
        let info = parse_balance_response(body, "$").unwrap();
        assert_eq!(info.total, Some(200.0));
        assert_eq!(info.remaining, Some(150.0));
    }

    #[cfg(feature = "balance")]
    #[test]
    fn parse_balance_unknown_schema_errors() {
        let body = r#"{"foo": "bar"}"#;
        let err = parse_balance_response(body, "$").unwrap_err();
        assert!(matches!(err, BalanceError::ParseError(_)));
    }
}
