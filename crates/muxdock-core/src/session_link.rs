//! Provider-neutral session-to-session message frames.
//!
//! The first transport adapter uses one compact JSON object per line.  The
//! `MUXDOCK_MSG_V1` prefix keeps these messages distinguishable from ordinary
//! provider output while leaving the payload independent of Claude, Codex,
//! `OpenCode`, or a server-side agent.

use std::{error::Error as StdError, fmt, str::Utf8Error};

use serde::{Deserialize, Serialize};

/// Prefix that identifies a `MuxDock` session-link message line.
pub const FRAME_PREFIX: &str = "MUXDOCK_MSG_V1";

/// Alias retained for callers that describe the prefix as a protocol marker.
pub const PROTOCOL_PREFIX: &str = FRAME_PREFIX;

/// Maximum number of bytes accepted for one complete encoded line.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// Maximum UTF-8 bytes in either endpoint identity.
pub const MAX_ENDPOINT_BYTES: usize = 1024;

/// Maximum UTF-8 bytes in a message identifier.
pub const MAX_ID_BYTES: usize = 256;

/// Maximum UTF-8 bytes in a message body before JSON encoding.
pub const MAX_TEXT_BYTES: usize = 48 * 1024;

/// One provider-neutral message exchanged between two `MuxDock` sessions.
///
/// The fields identify the sender, recipient, and stable message ID.  The
/// body is deliberately plain text; provider-specific envelopes and files are
/// handled by a higher protocol layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionLinkFrame {
    pub from: String,
    pub to: String,
    pub id: String,
    pub text: String,
}

/// Compatibility alias for callers that use "message" rather than "frame".
pub type SessionLinkMessage = SessionLinkFrame;

/// Failure while validating or decoding a session-link line.
#[derive(Debug)]
pub enum FrameError {
    /// The complete input, including an optional line ending, is too large.
    TooLarge { actual: usize, maximum: usize },
    /// The byte input is not valid UTF-8.
    InvalidUtf8(Utf8Error),
    /// The line does not begin with [`FRAME_PREFIX`].
    InvalidPrefix,
    /// The prefix was present but no JSON payload followed it.
    MissingPayload,
    /// The JSON payload is malformed or contains unknown/duplicate fields.
    InvalidJson(serde_json::Error),
    /// A decoded frame field violates its required shape or bound.
    InvalidField {
        field: &'static str,
        reason: &'static str,
    },
    /// A decoded line contains an unescaped line break.
    NotOneLine,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { actual, maximum } => {
                write!(
                    f,
                    "session-link frame is {actual} bytes; maximum is {maximum}"
                )
            }
            Self::InvalidUtf8(_) => f.write_str("session-link frame is not valid UTF-8"),
            Self::InvalidPrefix => f.write_str("session-link frame has an invalid prefix"),
            Self::MissingPayload => f.write_str("session-link frame has no JSON payload"),
            Self::InvalidJson(_) => f.write_str("session-link frame is not valid protocol JSON"),
            Self::InvalidField { field, reason } => {
                write!(f, "session-link field {field} is invalid: {reason}")
            }
            Self::NotOneLine => f.write_str("session-link frame must contain one line"),
        }
    }
}

impl StdError for FrameError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::InvalidUtf8(error) => Some(error),
            Self::InvalidJson(error) => Some(error),
            Self::TooLarge { .. }
            | Self::InvalidPrefix
            | Self::MissingPayload
            | Self::InvalidField { .. }
            | Self::NotOneLine => None,
        }
    }
}

impl From<serde_json::Error> for FrameError {
    fn from(error: serde_json::Error) -> Self {
        Self::InvalidJson(error)
    }
}

impl SessionLinkFrame {
    /// Construct and validate one message frame.
    ///
    /// # Errors
    ///
    /// Returns [`FrameError::InvalidField`] when an identity or message body
    /// is empty, contains a forbidden control character, or exceeds its bound.
    pub fn new(
        from: impl Into<String>,
        to: impl Into<String>,
        id: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<Self, FrameError> {
        let frame = Self {
            from: from.into(),
            to: to.into(),
            id: id.into(),
            text: text.into(),
        };
        frame.validate()?;
        Ok(frame)
    }

    /// Validate field bounds and line-safe identities.
    ///
    /// The text is allowed to contain newlines because JSON encoding escapes
    /// them on the wire.  Endpoint and ID fields cannot contain line breaks;
    /// accepting one there would make routing ambiguous for line-oriented
    /// transports.
    ///
    /// # Errors
    ///
    /// Returns [`FrameError::InvalidField`] when a required field is empty,
    /// contains a forbidden character, or exceeds its bound.
    pub fn validate(&self) -> Result<(), FrameError> {
        validate_identity("from", &self.from, MAX_ENDPOINT_BYTES)?;
        validate_identity("to", &self.to, MAX_ENDPOINT_BYTES)?;
        validate_identity("id", &self.id, MAX_ID_BYTES)?;
        validate_text(&self.text)
    }

    /// Encode this frame as one prefix-plus-JSON line without a trailing LF.
    ///
    /// # Errors
    ///
    /// Returns a validation or serialization error.  The encoded result is
    /// checked against [`MAX_FRAME_BYTES`] after adding the protocol prefix.
    pub fn encode(&self) -> Result<String, FrameError> {
        encode(self)
    }
}

fn validate_identity(field: &'static str, value: &str, maximum: usize) -> Result<(), FrameError> {
    if value.trim().is_empty() {
        return Err(FrameError::InvalidField {
            field,
            reason: "must not be empty",
        });
    }
    if value.len() > maximum {
        return Err(FrameError::InvalidField {
            field,
            reason: "exceeds the field size limit",
        });
    }
    if value
        .chars()
        .any(|character| character == '\0' || character == '\r' || character == '\n')
    {
        return Err(FrameError::InvalidField {
            field,
            reason: "contains a forbidden line or NUL character",
        });
    }
    Ok(())
}

fn validate_text(value: &str) -> Result<(), FrameError> {
    if value.trim().is_empty() {
        return Err(FrameError::InvalidField {
            field: "text",
            reason: "must not be empty",
        });
    }
    if value.len() > MAX_TEXT_BYTES {
        return Err(FrameError::InvalidField {
            field: "text",
            reason: "exceeds the field size limit",
        });
    }
    if value.chars().any(|character| character == '\0') {
        return Err(FrameError::InvalidField {
            field: "text",
            reason: "contains a NUL character",
        });
    }
    Ok(())
}

/// Encode a validated frame as one prefix-plus-JSON line without a trailing
/// line ending.
///
/// # Errors
///
/// Returns a validation or serialization error, or [`FrameError::TooLarge`]
/// when the encoded frame exceeds [`MAX_FRAME_BYTES`].
pub fn encode(frame: &SessionLinkFrame) -> Result<String, FrameError> {
    frame.validate()?;
    let payload = serde_json::to_string(frame)?;
    let encoded_len = FRAME_PREFIX
        .len()
        .saturating_add(1)
        .saturating_add(payload.len());
    if encoded_len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            actual: encoded_len,
            maximum: MAX_FRAME_BYTES,
        });
    }
    Ok(format!("{FRAME_PREFIX} {payload}"))
}

/// Encode a frame with the LF delimiter used by line-oriented transports.
///
/// # Errors
///
/// Returns any error from [`encode`].
pub fn encode_line(frame: &SessionLinkFrame) -> Result<String, FrameError> {
    let mut encoded = encode(frame)?;
    if encoded.len() == MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            actual: MAX_FRAME_BYTES + 1,
            maximum: MAX_FRAME_BYTES,
        });
    }
    encoded.push('\n');
    Ok(encoded)
}

/// Decode one complete prefix-plus-JSON line.
///
/// An optional final `LF` or `CRLF` is accepted.  No operation in this
/// function panics on malformed input; all failures are returned as
/// [`FrameError`].
///
/// # Errors
///
/// Returns [`FrameError`] for an oversized, non-UTF-8, malformed, or invalid
/// frame.
pub fn decode(bytes: &[u8]) -> Result<SessionLinkFrame, FrameError> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            actual: bytes.len(),
            maximum: MAX_FRAME_BYTES,
        });
    }
    let input = std::str::from_utf8(bytes).map_err(FrameError::InvalidUtf8)?;
    decode_str(input)
}

/// Decode one complete prefix-plus-JSON line from a string.
///
/// # Errors
///
/// Returns [`FrameError`] when the line is oversized, malformed, or fails
/// frame-field validation.
pub fn decode_str(input: &str) -> Result<SessionLinkFrame, FrameError> {
    if input.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge {
            actual: input.len(),
            maximum: MAX_FRAME_BYTES,
        });
    }
    let input = trim_line_ending(input);
    if input.contains('\r') || input.contains('\n') {
        return Err(FrameError::NotOneLine);
    }
    let Some(payload) = input.strip_prefix(FRAME_PREFIX) else {
        return Err(FrameError::InvalidPrefix);
    };
    if payload.is_empty() {
        return Err(FrameError::MissingPayload);
    }
    if !matches!(payload.as_bytes().first(), Some(b' ' | b'\t')) {
        return Err(FrameError::InvalidPrefix);
    }
    let payload = payload.trim_start_matches([' ', '\t']);
    if payload.is_empty() {
        return Err(FrameError::MissingPayload);
    }
    let frame = serde_json::from_str::<SessionLinkFrame>(payload)?;
    frame.validate()?;
    Ok(frame)
}

/// Alias matching the parser terminology used by provider adapters.
///
/// # Errors
///
/// Returns any error from [`decode_str`].
pub fn parse_frame(input: &str) -> Result<SessionLinkFrame, FrameError> {
    decode_str(input)
}

/// Alias matching byte-oriented transport readers.
///
/// # Errors
///
/// Returns any error from [`decode`].
pub fn parse_frame_bytes(bytes: &[u8]) -> Result<SessionLinkFrame, FrameError> {
    decode(bytes)
}

fn trim_line_ending(input: &str) -> &str {
    if input.ends_with('\n') {
        let stripped = &input[..input.len() - '\n'.len_utf8()];
        stripped.strip_suffix('\r').unwrap_or(stripped)
    } else {
        input.strip_suffix('\r').unwrap_or(input)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn frame() -> SessionLinkFrame {
        SessionLinkFrame::new("session-a", "session-b", "msg-1", "hello").unwrap()
    }

    #[test]
    fn round_trip_preserves_prefix_and_fields() {
        let original = frame();
        let encoded = encode_line(&original).unwrap();
        assert!(encoded.starts_with("MUXDOCK_MSG_V1 {"));
        assert_eq!(decode(encoded.as_bytes()).unwrap(), original);
    }

    #[test]
    fn accepts_lf_and_crlf_delimiters() {
        let encoded = encode(&frame()).unwrap();
        assert_eq!(decode_str(&format!("{encoded}\n")).unwrap(), frame());
        assert_eq!(decode_str(&format!("{encoded}\r\n")).unwrap(), frame());
    }

    #[test]
    fn rejects_missing_or_wrong_prefix() {
        assert!(matches!(decode_str("{}"), Err(FrameError::InvalidPrefix)));
        assert!(matches!(
            decode_str("MUXDOCK_MSG_V0 {}"),
            Err(FrameError::InvalidPrefix)
        ));
        assert!(matches!(
            decode_str(r#"MUXDOCK_MSG_V1{"from":"a","to":"b","id":"c","text":"d"}"#),
            Err(FrameError::InvalidPrefix)
        ));
        assert!(matches!(
            decode_str(FRAME_PREFIX),
            Err(FrameError::MissingPayload)
        ));
    }

    #[test]
    fn rejects_invalid_json_unknown_fields_and_trailing_lines() {
        assert!(matches!(
            decode_str("MUXDOCK_MSG_V1 {not-json}"),
            Err(FrameError::InvalidJson(_))
        ));
        assert!(matches!(
            decode_str(r#"MUXDOCK_MSG_V1 {"from":"a","to":"b","id":"c","text":"d","extra":1}"#),
            Err(FrameError::InvalidJson(_))
        ));
        let encoded = encode(&frame()).unwrap();
        assert!(matches!(
            decode_str(&format!("{encoded}\nsecond")),
            Err(FrameError::NotOneLine)
        ));
    }

    #[test]
    fn validates_required_fields_and_limits() {
        let empty = SessionLinkFrame {
            from: " ".into(),
            to: "b".into(),
            id: "c".into(),
            text: "d".into(),
        };
        assert!(matches!(
            empty.validate(),
            Err(FrameError::InvalidField { field: "from", .. })
        ));
        let newline_id = SessionLinkFrame {
            id: "line\nid".into(),
            ..frame()
        };
        assert!(matches!(
            newline_id.validate(),
            Err(FrameError::InvalidField { field: "id", .. })
        ));
        let too_long = SessionLinkFrame {
            text: "x".repeat(MAX_TEXT_BYTES + 1),
            ..frame()
        };
        assert!(matches!(
            too_long.validate(),
            Err(FrameError::InvalidField { field: "text", .. })
        ));
    }

    #[test]
    fn rejects_oversized_and_non_utf8_input_without_panicking() {
        let oversized = vec![b'x'; MAX_FRAME_BYTES + 1];
        assert!(matches!(
            decode(&oversized),
            Err(FrameError::TooLarge { .. })
        ));
        assert!(matches!(
            decode(&[0xff, 0xfe]),
            Err(FrameError::InvalidUtf8(_))
        ));
    }

    #[test]
    fn escaped_text_remains_one_wire_line() {
        let frame = SessionLinkFrame::new("a", "b", "c", "first\nsecond").unwrap();
        let encoded = encode(&frame).unwrap();
        assert!(!encoded.contains('\n'));
        assert_eq!(decode_str(&encoded).unwrap(), frame);
    }
}
