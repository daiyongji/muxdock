//! GitHub OAuth device flow + Copilot session token exchange.
//!
//! Implements the same unregistered-app pattern used by opencode,
//! copilot.vim, and Zed: a hardcoded VS Code Copilot `client_id`, plus
//! `Editor-Version` headers on the `copilot_internal` endpoint.

use std::time::{Duration, SystemTime};

pub const COPILOT_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";
pub const COPILOT_SCOPE: &str = "read:user";

#[derive(Clone, Debug)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: Duration,
    pub expires_in: Duration,
}

#[derive(Clone, Debug)]
pub enum PollOutcome {
    Pending,
    SlowDown(Duration),
    Authorized(String),
    Denied,
    Expired,
    Error(String),
}

#[derive(Clone, Debug)]
pub struct CopilotSession {
    pub token: String,
    pub expires_at: SystemTime,
    pub endpoint_api: Option<String>,
}

#[derive(Clone, Debug)]
pub enum OAuthError {
    NetworkError(String),
    AuthError(String),
    ParseError(String),
    Denied,
    Expired,
}

impl std::fmt::Display for OAuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NetworkError(s) => write!(f, "network error: {s}"),
            Self::AuthError(s) => write!(f, "auth error: {s}"),
            Self::ParseError(s) => write!(f, "parse error: {s}"),
            Self::Denied => write!(f, "authorization denied"),
            Self::Expired => write!(f, "device code expired"),
        }
    }
}

#[cfg(feature = "balance")]
pub(crate) fn parse_device_code_response(body: &str) -> Result<DeviceCode, OAuthError> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| OAuthError::ParseError(e.to_string()))?;
    let s = |k: &str| {
        v.get(k)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| OAuthError::ParseError(format!("missing string field {k}")))
    };
    let n = |k: &str, default: u64| -> u64 {
        v.get(k)
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(default)
    };
    Ok(DeviceCode {
        device_code: s("device_code")?,
        user_code: s("user_code")?,
        verification_uri: s("verification_uri")?,
        interval: Duration::from_secs(n("interval", 5)),
        expires_in: Duration::from_secs(n("expires_in", 900)),
    })
}

#[cfg(feature = "balance")]
pub(crate) fn parse_poll_response(body: &str) -> PollOutcome {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
        return PollOutcome::Error(format!("invalid JSON: {body}"));
    };
    if let Some(token) = v.get("access_token").and_then(serde_json::Value::as_str) {
        return PollOutcome::Authorized(token.to_string());
    }
    match v.get("error").and_then(serde_json::Value::as_str) {
        Some("authorization_pending") => PollOutcome::Pending,
        Some("slow_down") => {
            let interval = v
                .get("interval")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(10);
            PollOutcome::SlowDown(Duration::from_secs(interval))
        }
        Some("access_denied") => PollOutcome::Denied,
        Some("expired_token") => PollOutcome::Expired,
        Some(other) => PollOutcome::Error(other.to_string()),
        None => PollOutcome::Error(format!("unrecognized response: {body}")),
    }
}

#[cfg(feature = "balance")]
pub(crate) fn parse_copilot_session_response(body: &str) -> Result<CopilotSession, OAuthError> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| OAuthError::ParseError(e.to_string()))?;
    let token = v
        .get("token")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| OAuthError::ParseError("missing token".to_string()))?
        .to_string();
    let expires_at_secs = v
        .get("expires_at")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let expires_at = SystemTime::UNIX_EPOCH + Duration::from_secs(expires_at_secs);
    let endpoint_api = v
        .get("endpoints")
        .and_then(|e| e.get("api"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    Ok(CopilotSession {
        token,
        expires_at,
        endpoint_api,
    })
}

#[cfg(feature = "balance")]
pub(crate) fn parse_user_login(body: &str) -> Result<String, OAuthError> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| OAuthError::ParseError(e.to_string()))?;
    v.get("login")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| OAuthError::ParseError("missing login field".to_string()))
}

#[cfg(feature = "balance")]
pub(crate) fn parse_models_list(body: &str) -> Result<Vec<String>, OAuthError> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| OAuthError::ParseError(e.to_string()))?;
    let arr = v
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| OAuthError::ParseError("missing data array".to_string()))?;
    Ok(arr
        .iter()
        .filter_map(|m| {
            m.get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        })
        .collect())
}

#[cfg(feature = "balance")]
const EDITOR_VERSION: &str = concat!("muxdock/", env!("CARGO_PKG_VERSION"));

#[cfg(feature = "balance")]
fn http_client() -> Result<reqwest::blocking::Client, OAuthError> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(EDITOR_VERSION)
        .build()
        .map_err(|e| OAuthError::NetworkError(e.to_string()))
}

/// Request a device code from GitHub to begin the OAuth device flow.
///
/// # Errors
///
/// Returns `OAuthError::NetworkError` on HTTP transport failures or non-2xx responses.
/// Returns `OAuthError::ParseError` if the response body cannot be parsed.
#[cfg(feature = "balance")]
pub fn request_device_code() -> Result<DeviceCode, OAuthError> {
    let client = http_client()?;
    let resp = client
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .form(&[("client_id", COPILOT_CLIENT_ID), ("scope", COPILOT_SCOPE)])
        .send()
        .map_err(|e| OAuthError::NetworkError(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(OAuthError::NetworkError(format!("HTTP {}", resp.status())));
    }
    let body = resp
        .text()
        .map_err(|e| OAuthError::ParseError(e.to_string()))?;
    parse_device_code_response(&body)
}

/// Poll GitHub for an OAuth access token using the device code.
#[cfg(feature = "balance")]
#[must_use]
pub fn poll_for_token(device_code: &str) -> PollOutcome {
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return PollOutcome::Error(e.to_string()),
    };
    let resp = match client
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .form(&[
            ("client_id", COPILOT_CLIENT_ID),
            ("device_code", device_code),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .send()
    {
        Ok(r) => r,
        Err(e) => return PollOutcome::Error(e.to_string()),
    };
    let body = match resp.text() {
        Ok(b) => b,
        Err(e) => return PollOutcome::Error(e.to_string()),
    };
    parse_poll_response(&body)
}

/// Exchange a GitHub OAuth token for a short-lived Copilot session token.
///
/// # Errors
///
/// Returns `OAuthError::AuthError` on 401/403 responses.
/// Returns `OAuthError::NetworkError` on transport failures or other non-2xx responses.
/// Returns `OAuthError::ParseError` if the response body cannot be parsed.
#[cfg(feature = "balance")]
pub fn exchange_copilot_token(oauth_token: &str) -> Result<CopilotSession, OAuthError> {
    let client = http_client()?;
    let resp = client
        .get("https://api.github.com/copilot_internal/v2/token")
        .header("Authorization", format!("Bearer {oauth_token}"))
        .header("Editor-Version", EDITOR_VERSION)
        .header("Editor-Plugin-Version", EDITOR_VERSION)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| OAuthError::NetworkError(e.to_string()))?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        || resp.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(OAuthError::AuthError(format!("HTTP {}", resp.status())));
    }
    if !resp.status().is_success() {
        return Err(OAuthError::NetworkError(format!("HTTP {}", resp.status())));
    }
    let body = resp
        .text()
        .map_err(|e| OAuthError::ParseError(e.to_string()))?;
    parse_copilot_session_response(&body)
}

/// Fetch the authenticated GitHub user's login name.
///
/// # Errors
///
/// Returns `OAuthError::NetworkError` on transport failures or non-2xx responses.
/// Returns `OAuthError::ParseError` if the response body cannot be parsed.
#[cfg(feature = "balance")]
pub fn fetch_user_login(oauth_token: &str) -> Result<String, OAuthError> {
    let client = http_client()?;
    let resp = client
        .get("https://api.github.com/user")
        .header("Authorization", format!("Bearer {oauth_token}"))
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|e| OAuthError::NetworkError(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(OAuthError::NetworkError(format!("HTTP {}", resp.status())));
    }
    let body = resp
        .text()
        .map_err(|e| OAuthError::ParseError(e.to_string()))?;
    parse_user_login(&body)
}

/// Fetch the list of model IDs available via the Copilot session.
///
/// # Errors
///
/// Returns `OAuthError::NetworkError` on transport failures or non-2xx responses.
/// Returns `OAuthError::ParseError` if the response body cannot be parsed.
#[cfg(feature = "balance")]
pub fn fetch_copilot_models(session: &CopilotSession) -> Result<Vec<String>, OAuthError> {
    let endpoint = session
        .endpoint_api
        .as_deref()
        .unwrap_or("https://api.githubcopilot.com");
    let url = format!("{}/models", endpoint.trim_end_matches('/'));
    let client = http_client()?;
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {}", session.token))
        .header("Editor-Version", EDITOR_VERSION)
        .header("Editor-Plugin-Version", EDITOR_VERSION)
        .header("Copilot-Integration-Id", "vscode-chat")
        .header("Accept", "application/json")
        .send()
        .map_err(|e| OAuthError::NetworkError(e.to_string()))?;
    if !resp.status().is_success() {
        return Err(OAuthError::NetworkError(format!("HTTP {}", resp.status())));
    }
    let body = resp
        .text()
        .map_err(|e| OAuthError::ParseError(e.to_string()))?;
    parse_models_list(&body)
}

#[cfg(all(test, feature = "balance"))]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn parse_device_code_response_extracts_fields() {
        let body = r#"{
            "device_code": "abc123",
            "user_code": "WXYZ-1234",
            "verification_uri": "https://github.com/login/device",
            "expires_in": 900,
            "interval": 5
        }"#;
        let d = parse_device_code_response(body).unwrap();
        assert_eq!(d.device_code, "abc123");
        assert_eq!(d.user_code, "WXYZ-1234");
        assert_eq!(d.verification_uri, "https://github.com/login/device");
        assert_eq!(d.expires_in, Duration::from_mins(15)); // 900 s; clippy prefers from_mins
        assert_eq!(d.interval, Duration::from_secs(5));
    }

    #[test]
    fn parse_poll_response_authorized() {
        let body = r#"{"access_token": "gho_xxx", "token_type": "bearer", "scope": "read:user"}"#;
        match parse_poll_response(body) {
            PollOutcome::Authorized(t) => assert_eq!(t, "gho_xxx"),
            other => panic!("expected Authorized, got {other:?}"),
        }
    }

    #[test]
    fn parse_poll_response_pending() {
        let body = r#"{"error": "authorization_pending"}"#;
        assert!(matches!(parse_poll_response(body), PollOutcome::Pending));
    }

    #[test]
    fn parse_poll_response_slow_down() {
        let body = r#"{"error": "slow_down", "interval": 10}"#;
        match parse_poll_response(body) {
            PollOutcome::SlowDown(d) => assert_eq!(d, Duration::from_secs(10)),
            other => panic!("expected SlowDown, got {other:?}"),
        }
    }

    #[test]
    fn parse_poll_response_denied() {
        let body = r#"{"error": "access_denied"}"#;
        assert!(matches!(parse_poll_response(body), PollOutcome::Denied));
    }

    #[test]
    fn parse_poll_response_expired() {
        let body = r#"{"error": "expired_token"}"#;
        assert!(matches!(parse_poll_response(body), PollOutcome::Expired));
    }

    #[test]
    fn parse_copilot_session_response_extracts_token_and_expiry() {
        let body = r#"{
            "token": "tok_xxx",
            "expires_at": 1700000000,
            "endpoints": {"api": "https://api.githubcopilot.com"}
        }"#;
        let s = parse_copilot_session_response(body).unwrap();
        assert_eq!(s.token, "tok_xxx");
        assert_eq!(
            s.endpoint_api.as_deref(),
            Some("https://api.githubcopilot.com")
        );
    }

    #[test]
    fn parse_user_login_extracts_login() {
        let body = r#"{"login": "octocat", "id": 42}"#;
        assert_eq!(parse_user_login(body).unwrap(), "octocat");
    }

    #[test]
    fn parse_models_list_extracts_ids() {
        let body = r#"{"data": [
            {"id": "gpt-4o", "name": "GPT-4o"},
            {"id": "claude-sonnet-4", "name": "Claude Sonnet"}
        ]}"#;
        let ids = parse_models_list(body).unwrap();
        assert_eq!(ids, vec!["gpt-4o", "claude-sonnet-4"]);
    }
}
