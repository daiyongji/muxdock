//! Share links keep all invitation data in the URL fragment (never an HTTP query).

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt};
use url::Url;

use crate::{
    PROJECT_PROTOCOL_VERSION,
    crypto::{decode_hex, host_id},
};

pub const INVITE_MAX_BYTES: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InviteError;
impl fmt::Display for InviteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid shared-project invitation")
    }
}
impl Error for InviteError {}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInvite {
    pub version: u16,
    pub broker_url: String,
    pub host_public_key: String,
    pub project_id: String,
    pub invite_secret: String,
}

impl fmt::Debug for ProjectInvite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectInvite")
            .field("version", &self.version)
            .field("project_id", &self.project_id)
            .finish_non_exhaustive()
    }
}

impl ProjectInvite {
    /// Validate the endpoint, protocol, Host pin and 256-bit invite capability.
    /// # Errors
    /// Rejects insecure remote `WebSockets`, credentials, fragments and invalid IDs.
    pub fn validate(&self) -> Result<(), InviteError> {
        if self.version != PROJECT_PROTOCOL_VERSION
            || self.project_id.is_empty()
            || self.project_id.len() > 128
            || !self
                .project_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        {
            return Err(InviteError);
        }
        host_id(&self.host_public_key).map_err(|_| InviteError)?;
        decode_hex(&self.invite_secret, 32).map_err(|_| InviteError)?;
        validate_broker_url(&self.broker_url)
    }

    /// Encode an invite into a browser entry point's fragment.
    /// # Errors
    /// Rejects malformed invitations or insecure remote browser origins.
    pub fn to_url(&self, web_entry: &str) -> Result<String, InviteError> {
        self.validate()?;
        let mut url = Url::parse(web_entry).map_err(|_| InviteError)?;
        if !safe_endpoint(&url, "https", "http") {
            return Err(InviteError);
        }
        let json = serde_json::to_vec(self).map_err(|_| InviteError)?;
        url.set_fragment(Some(&format!("invite={}", URL_SAFE_NO_PAD.encode(json))));
        let encoded: String = url.into();
        if encoded.len() > INVITE_MAX_BYTES {
            return Err(InviteError);
        }
        Ok(encoded)
    }

    /// Decode a fragment-only invitation without disclosing parse input in errors.
    /// # Errors
    /// Rejects invalid, oversized or unsupported links.
    pub fn from_url(text: &str) -> Result<Self, InviteError> {
        if text.len() > INVITE_MAX_BYTES {
            return Err(InviteError);
        }
        let url = Url::parse(text).map_err(|_| InviteError)?;
        let encoded = url
            .fragment()
            .and_then(|f| f.strip_prefix("invite="))
            .ok_or(InviteError)?;
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| InviteError)?;
        let invite: Self = serde_json::from_slice(&bytes).map_err(|_| InviteError)?;
        let mut origin = url;
        origin.set_fragment(None);
        if !safe_endpoint(&origin, "https", "http") {
            return Err(InviteError);
        }
        invite.validate()?;
        Ok(invite)
    }
}

/// Validate a relay endpoint without requiring a project invitation (admin pairing).
/// # Errors
/// Rejects insecure remote URLs, credentials, query strings or fragments.
pub fn validate_broker_url(text: &str) -> Result<(), InviteError> {
    let broker = Url::parse(text).map_err(|_| InviteError)?;
    if text.len() > 2048 || !safe_endpoint(&broker, "wss", "ws") {
        return Err(InviteError);
    }
    Ok(())
}

fn safe_endpoint(url: &Url, secure_scheme: &str, local_scheme: &str) -> bool {
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    (url.scheme() == secure_scheme || (url.scheme() == local_scheme && loopback))
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::crypto::{KeyPair, random_secret};

    fn invitation() -> ProjectInvite {
        ProjectInvite {
            version: PROJECT_PROTOCOL_VERSION,
            broker_url: "wss://relay.example/projects/v1/ws".into(),
            host_public_key: KeyPair::generate().unwrap().public_key_hex(),
            project_id: "project-1".into(),
            invite_secret: random_secret().unwrap(),
        }
    }

    #[test]
    fn share_link_keeps_capabilities_out_of_http_request() {
        let invite = invitation();
        let url = invite.to_url("https://relay.example/projects").unwrap();
        let parsed = Url::parse(&url).unwrap();
        assert!(parsed.query().is_none());
        assert_eq!(parsed.path(), "/projects");
        let decoded = ProjectInvite::from_url(&url).unwrap();
        assert_eq!(decoded.invite_secret, invite.invite_secret);
        assert_eq!(decoded.host_public_key, invite.host_public_key);
        assert!(!format!("{invite:?}").contains(&invite.invite_secret));
    }

    #[test]
    fn rejects_unsafe_endpoints_versions_and_malformed_keys() {
        let mut invite = invitation();
        for url in [
            "ws://relay.example/ws",
            "wss://user:pass@relay.example/ws",
            "wss://relay.example/ws?token=x",
            "wss://relay.example/ws#x",
        ] {
            invite.broker_url = url.into();
            assert!(invite.validate().is_err());
        }
        invite.broker_url = "ws://127.0.0.1:8787/projects/v1/ws".into();
        assert!(invite.validate().is_ok());
        invite.version += 1;
        assert!(invite.validate().is_err());
        invite.version = PROJECT_PROTOCOL_VERSION;
        invite.host_public_key = "04".repeat(65);
        assert!(invite.validate().is_err());
        assert!(ProjectInvite::from_url(&"x".repeat(INVITE_MAX_BYTES + 1)).is_err());
    }
}
