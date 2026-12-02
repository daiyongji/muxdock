//! Versioned Claude Code inbox frames.
//!
//! The socket wire format is reverse-engineered rather than a stable public
//! API. Keep this module provider-specific, version-gated and separate from
//! the provider-neutral `MuxDock` relay frame. A transport adapter must probe
//! the target session before sending these frames and fall back safely when
//! the peer protocol is unavailable.

use std::{error::Error as StdError, fmt};

use serde::{Deserialize, Serialize};

/// Current inbox frame version observed in Claude Code's local protocol.
pub const CLAUDE_INBOX_PROTOCOL_VERSION: u8 = 1;
/// Maximum UTF-8 bytes in one message body accepted by the adapter.
pub const MAX_CLAUDE_INBOX_TEXT_BYTES: usize = 48 * 1024;
/// Maximum UTF-8 bytes in an address or session identity.
pub const MAX_CLAUDE_INBOX_ID_BYTES: usize = 1024;

/// Claude inbox delivery priority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaudeInboxPriority {
    Now,
    #[default]
    Next,
    Later,
}

/// User content nested inside a Claude inbox user frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeInboxMessage {
    pub role: String,
    pub content: String,
}

/// One Claude inbox user frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeInboxUserFrame {
    #[serde(rename = "msgV")]
    pub msg_v: u8,
    pub msg_id: String,
    #[serde(rename = "type")]
    pub frame_type: String,
    pub message: ClaudeInboxMessage,
    #[serde(default)]
    pub priority: ClaudeInboxPriority,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub session_id: String,
}

impl ClaudeInboxUserFrame {
    /// Construct a validated user frame.
    ///
    /// # Errors
    ///
    /// Returns [`ClaudeInboxError`] for unsupported frame values or bounds.
    pub fn new(
        msg_id: impl Into<String>,
        session_id: impl Into<String>,
        content: impl Into<String>,
        from: Option<String>,
    ) -> Result<Self, ClaudeInboxError> {
        let frame = Self {
            msg_v: CLAUDE_INBOX_PROTOCOL_VERSION,
            msg_id: msg_id.into(),
            frame_type: "user".into(),
            message: ClaudeInboxMessage {
                role: "user".into(),
                content: content.into(),
            },
            priority: ClaudeInboxPriority::Next,
            from,
            session_id: session_id.into(),
        };
        frame.validate()?;
        Ok(frame)
    }

    /// Validate the frame before a transport writes it.
    ///
    /// # Errors
    ///
    /// Returns [`ClaudeInboxError`] when the peer protocol or field bounds do
    /// not match this adapter's supported contract.
    pub fn validate(&self) -> Result<(), ClaudeInboxError> {
        if self.msg_v != CLAUDE_INBOX_PROTOCOL_VERSION {
            return Err(ClaudeInboxError::UnsupportedVersion(self.msg_v));
        }
        if self.frame_type != "user" {
            return Err(ClaudeInboxError::InvalidField("type"));
        }
        if self.message.role != "user" {
            return Err(ClaudeInboxError::InvalidField("message.role"));
        }
        validate_id("msg_id", &self.msg_id)?;
        validate_id("session_id", &self.session_id)?;
        validate_text(&self.message.content)?;
        if let Some(from) = &self.from {
            validate_id("from", from)?;
        }
        Ok(())
    }

    /// Encode one newline-delimited frame.
    ///
    /// # Errors
    ///
    /// Returns [`ClaudeInboxError`] when validation or JSON encoding fails.
    pub fn encode_line(&self) -> Result<String, ClaudeInboxError> {
        self.validate()?;
        let mut line = serde_json::to_string(self).map_err(ClaudeInboxError::Json)?;
        line.push('\n');
        Ok(line)
    }
}

/// Receipt status emitted by a Claude inbox peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaudeInboxReceiptStatus {
    Held,
    Denied,
    Expired,
    Delivered,
}

/// Claude control receipt for an earlier user frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeInboxReceipt {
    #[serde(rename = "type")]
    pub frame_type: String,
    pub action: String,
    pub status: ClaudeInboxReceiptStatus,
    pub orig_msg_id: String,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl ClaudeInboxReceipt {
    /// Decode and validate a receipt line.
    ///
    /// # Errors
    ///
    /// Returns [`ClaudeInboxError`] for malformed JSON or an unsupported
    /// control frame.
    pub fn decode_line(line: &str) -> Result<Self, ClaudeInboxError> {
        let receipt: Self =
            serde_json::from_str(line.trim_end()).map_err(ClaudeInboxError::Json)?;
        if receipt.frame_type != "control" || receipt.action != "peer_message_status" {
            return Err(ClaudeInboxError::InvalidField("control action"));
        }
        validate_id("orig_msg_id", &receipt.orig_msg_id)?;
        if let Some(from) = &receipt.from {
            validate_id("from", from)?;
        }
        Ok(receipt)
    }
}

/// Error raised while validating or encoding Claude inbox frames.
#[derive(Debug)]
pub enum ClaudeInboxError {
    UnsupportedVersion(u8),
    InvalidField(&'static str),
    TooLong { field: &'static str, maximum: usize },
    InvalidUtf8Text,
    Json(serde_json::Error),
}

impl fmt::Display for ClaudeInboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported Claude inbox protocol version {version}")
            }
            Self::InvalidField(field) => write!(f, "invalid Claude inbox field {field}"),
            Self::TooLong { field, maximum } => {
                write!(f, "Claude inbox field {field} exceeds {maximum} bytes")
            }
            Self::InvalidUtf8Text => f.write_str("Claude inbox text contains NUL"),
            Self::Json(error) => write!(f, "Claude inbox JSON error: {error}"),
        }
    }
}

impl StdError for ClaudeInboxError {}

fn validate_id(field: &'static str, value: &str) -> Result<(), ClaudeInboxError> {
    if value.trim().is_empty()
        || value
            .chars()
            .any(|character| character == '\0' || character == '\r' || character == '\n')
    {
        return Err(ClaudeInboxError::InvalidField(field));
    }
    if value.len() > MAX_CLAUDE_INBOX_ID_BYTES {
        return Err(ClaudeInboxError::TooLong {
            field,
            maximum: MAX_CLAUDE_INBOX_ID_BYTES,
        });
    }
    Ok(())
}

fn validate_text(value: &str) -> Result<(), ClaudeInboxError> {
    if value.contains('\0') {
        return Err(ClaudeInboxError::InvalidUtf8Text);
    }
    if value.len() > MAX_CLAUDE_INBOX_TEXT_BYTES {
        return Err(ClaudeInboxError::TooLong {
            field: "message.content",
            maximum: MAX_CLAUDE_INBOX_TEXT_BYTES,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn user_frame_round_trips_as_documented_shape() {
        let frame = ClaudeInboxUserFrame::new(
            "msg-1",
            "session-2",
            "build finished",
            Some("uds:/tmp/sender.sock".into()),
        )
        .expect("valid frame");
        let line = frame.encode_line().expect("encode");
        assert!(line.contains("\"msgV\":1"));
        assert!(line.contains("\"type\":\"user\""));
        let decoded: ClaudeInboxUserFrame = serde_json::from_str(line.trim()).expect("decode");
        assert_eq!(decoded, frame);
    }

    #[test]
    fn receipt_decodes_delivery_statuses() {
        let receipt = ClaudeInboxReceipt::decode_line(
            r#"{"type":"control","action":"peer_message_status","status":"delivered","orig_msg_id":"m1","from":"uds:/tmp/s.sock"}"#,
        )
        .expect("receipt");
        assert_eq!(receipt.status, ClaudeInboxReceiptStatus::Delivered);
        assert_eq!(receipt.orig_msg_id, "m1");
    }

    #[test]
    fn unsupported_version_and_nul_are_rejected() {
        let mut frame = ClaudeInboxUserFrame::new("m", "s", "text", None).expect("frame");
        frame.msg_v = 2;
        assert!(matches!(
            frame.validate(),
            Err(ClaudeInboxError::UnsupportedVersion(2))
        ));
        frame.msg_v = 1;
        frame.message.content.push('\0');
        assert!(matches!(
            frame.validate(),
            Err(ClaudeInboxError::InvalidUtf8Text)
        ));
    }
}
