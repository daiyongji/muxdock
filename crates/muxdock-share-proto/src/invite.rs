use crate::{
    INVITE_MAX_BYTES, SHARE_PROTOCOL_VERSION,
    ids::{JoinToken, RoomKey, SessionId},
};
use std::{error::Error as StdError, fmt, net::IpAddr};
use url::{Url, form_urlencoded};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const LABEL_MAX_BYTES: usize = 128;

/// Transport policy applied after syntactic invite parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerUrlPolicy {
    Production,
    LoopbackDevelopment,
}

/// Parsed invitation with broker-visible capability and broker-invisible key.
pub struct Invite {
    broker: Url,
    sid: SessionId,
    token: JoinToken,
    room_key: RoomKey,
    label: Option<String>,
}

impl Invite {
    /// Construct a validated invite from already parsed components.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] when the broker URL violates `policy` or the
    /// optional display label violates protocol bounds.
    pub fn new(
        broker: Url,
        sid: SessionId,
        token: JoinToken,
        room_key: RoomKey,
        label: Option<String>,
        policy: BrokerUrlPolicy,
    ) -> Result<Self, ParseError> {
        validate_broker_url(&broker, policy)?;
        validate_label(label.as_deref())?;
        Ok(Self {
            broker,
            sid,
            token,
            room_key,
            label,
        })
    }

    /// Parse an invite under production policy (`wss://` only).
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for malformed, oversized, incomplete, duplicate,
    /// unsupported, or policy-invalid invite data.
    pub fn parse(encoded: &str) -> Result<Self, ParseError> {
        Self::parse_with_policy(encoded, BrokerUrlPolicy::Production)
    }

    /// Parse an invite under an explicit broker transport policy.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] for malformed, oversized, incomplete, duplicate,
    /// unsupported, or policy-invalid invite data.
    pub fn parse_with_policy(encoded: &str, policy: BrokerUrlPolicy) -> Result<Self, ParseError> {
        if encoded.len() > INVITE_MAX_BYTES {
            return Err(ParseError::TooLong);
        }
        validate_percent_encoding(encoded)?;
        let url = Url::parse(encoded).map_err(|_| ParseError::InvalidUrl)?;
        if url.scheme() != "muxdock" {
            return Err(ParseError::InvalidScheme);
        }
        if url.host_str() != Some("join") || !matches!(url.path(), "" | "/") {
            return Err(ParseError::InvalidAction);
        }
        if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
            return Err(ParseError::InvalidUrl);
        }

        let mut broker = None;
        let mut sid = None;
        let mut token: Option<Zeroizing<String>> = None;
        let mut label = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "broker" => set_once(&mut broker, value.into_owned(), "broker")?,
                "sid" => set_once(&mut sid, value.into_owned(), "sid")?,
                "token" => set_once(&mut token, Zeroizing::new(value.into_owned()), "token")?,
                "label" => set_once(&mut label, value.into_owned(), "label")?,
                _ => return Err(ParseError::UnexpectedField),
            }
        }

        let broker = parse_broker_url(&broker.ok_or(ParseError::MissingField("broker"))?, policy)?;
        let sid = SessionId::parse_base64url(&sid.ok_or(ParseError::MissingField("sid"))?)
            .map_err(|_| ParseError::InvalidSessionId)?;
        let token = JoinToken::parse_base64url(&token.ok_or(ParseError::MissingField("token"))?)
            .map_err(|_| ParseError::InvalidJoinToken)?;
        validate_label(label.as_deref())?;

        let fragment = url.fragment().ok_or(ParseError::MissingField("rk"))?;
        let mut version = None;
        let mut room_key: Option<Zeroizing<String>> = None;
        for (key, value) in form_urlencoded::parse(fragment.as_bytes()) {
            match key.as_ref() {
                "v" => {
                    let parsed = value
                        .parse::<u16>()
                        .map_err(|_| ParseError::UnsupportedVersion)?;
                    set_once(&mut version, parsed, "v")?;
                }
                "rk" => set_once(&mut room_key, Zeroizing::new(value.into_owned()), "rk")?,
                _ => return Err(ParseError::UnexpectedField),
            }
        }
        if version.ok_or(ParseError::MissingField("v"))? != SHARE_PROTOCOL_VERSION {
            return Err(ParseError::UnsupportedVersion);
        }
        let room_key = RoomKey::parse_base64url(&room_key.ok_or(ParseError::MissingField("rk"))?)
            .map_err(|_| ParseError::InvalidRoomKey)?;

        Ok(Self {
            broker,
            sid,
            token,
            room_key,
            label,
        })
    }

    /// Render the complete bearer invite. The returned wrapper redacts `Debug`
    /// and zeroizes its owned string on drop.
    #[must_use]
    pub fn to_invite_string(&self) -> InviteString {
        let token = self.token.to_base64url();
        let room_key = self.room_key.to_base64url();

        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("broker", self.broker.as_str());
        query.append_pair("sid", &self.sid.to_base64url());
        query.append_pair("token", &token);
        if let Some(label) = &self.label {
            query.append_pair("label", label);
        }
        let query = Zeroizing::new(query.finish());

        let mut fragment = form_urlencoded::Serializer::new(String::new());
        fragment.append_pair("v", &SHARE_PROTOCOL_VERSION.to_string());
        fragment.append_pair("rk", &room_key);
        let fragment = Zeroizing::new(fragment.finish());

        let mut rendered =
            String::with_capacity("muxdock://join?".len() + query.len() + fragment.len() + 1);
        rendered.push_str("muxdock://join?");
        rendered.push_str(&query);
        rendered.push('#');
        rendered.push_str(&fragment);
        InviteString(rendered)
    }

    #[must_use]
    pub const fn broker_request_url(&self) -> &Url {
        &self.broker
    }

    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.sid
    }

    #[must_use]
    pub const fn join_token(&self) -> &JoinToken {
        &self.token
    }

    #[must_use]
    pub const fn room_key(&self) -> &RoomKey {
        &self.room_key
    }

    #[must_use]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }
}

/// Parse and validate one broker WebSocket endpoint.
///
/// This is the shared validation entry point for saved client configuration
/// and invite construction. Production accepts only `wss://`; explicit local
/// development additionally accepts `ws://` on a loopback host.
///
/// # Errors
///
/// Returns [`ParseError`] for malformed, credential-bearing, fragmented, or
/// policy-incompatible endpoints.
pub fn parse_broker_url(encoded: &str, policy: BrokerUrlPolicy) -> Result<Url, ParseError> {
    let url = Url::parse(encoded).map_err(|_| ParseError::InvalidBrokerUrl)?;
    validate_broker_url(&url, policy)?;
    Ok(url)
}

impl fmt::Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invite")
            .field("broker", &self.broker)
            .field("sid", &self.sid)
            .field("token", &"<redacted>")
            .field("room_key", &"<redacted>")
            .field("label", &self.label)
            .finish()
    }
}

/// Complete bearer invite with redacted formatting and zeroizing drop.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct InviteString(String);

impl InviteString {
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for InviteString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InviteString(<redacted>)")
    }
}

/// Invite syntax or broker-policy failure. No variant stores bearer input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseError {
    TooLong,
    InvalidPercentEncoding,
    InvalidUrl,
    InvalidScheme,
    InvalidAction,
    MissingField(&'static str),
    DuplicateField(&'static str),
    UnexpectedField,
    InvalidBrokerUrl,
    InsecureBroker,
    InvalidSessionId,
    InvalidJoinToken,
    InvalidRoomKey,
    UnsupportedVersion,
    LabelTooLong,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => f.write_str("invite exceeds the protocol limit"),
            Self::InvalidPercentEncoding => f.write_str("invite has invalid percent encoding"),
            Self::InvalidUrl => f.write_str("invite is not a valid MuxDock URL"),
            Self::InvalidScheme => f.write_str("invite uses an unsupported URL scheme"),
            Self::InvalidAction => f.write_str("invite does not target the join action"),
            Self::MissingField(field) => write!(f, "invite is missing required field {field}"),
            Self::DuplicateField(field) => write!(f, "invite repeats field {field}"),
            Self::UnexpectedField => f.write_str("invite contains an unsupported field"),
            Self::InvalidBrokerUrl => f.write_str("invite contains an invalid broker URL"),
            Self::InsecureBroker => f.write_str("broker URL violates the transport policy"),
            Self::InvalidSessionId => f.write_str("invite contains an invalid session ID"),
            Self::InvalidJoinToken => f.write_str("invite contains an invalid join token"),
            Self::InvalidRoomKey => f.write_str("invite contains an invalid room key"),
            Self::UnsupportedVersion => f.write_str("invite uses an unsupported protocol version"),
            Self::LabelTooLong => f.write_str("invite label exceeds the protocol limit"),
        }
    }
}

impl StdError for ParseError {}

fn set_once<T>(slot: &mut Option<T>, value: T, field: &'static str) -> Result<(), ParseError> {
    if slot.replace(value).is_some() {
        return Err(ParseError::DuplicateField(field));
    }
    Ok(())
}

fn validate_label(label: Option<&str>) -> Result<(), ParseError> {
    if label.is_some_and(|label| label.len() > LABEL_MAX_BYTES) {
        return Err(ParseError::LabelTooLong);
    }
    Ok(())
}

fn validate_broker_url(url: &Url, policy: BrokerUrlPolicy) -> Result<(), ParseError> {
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(ParseError::InvalidBrokerUrl);
    }
    match (url.scheme(), policy) {
        ("wss", _) => Ok(()),
        ("ws", BrokerUrlPolicy::LoopbackDevelopment) if is_loopback(url) => Ok(()),
        ("ws", _) => Err(ParseError::InsecureBroker),
        _ => Err(ParseError::InvalidBrokerUrl),
    }
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

fn validate_percent_encoding(encoded: &str) -> Result<(), ParseError> {
    let bytes = encoded.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let valid = bytes
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit));
            if !valid {
                return Err(ParseError::InvalidPercentEncoding);
            }
            index += 3;
        } else {
            index += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{BrokerUrlPolicy, Invite, ParseError, parse_broker_url};
    use crate::{
        INVITE_MAX_BYTES, SHARE_PROTOCOL_VERSION,
        ids::{JoinToken, RoomKey, SessionId},
    };
    use url::Url;

    fn invite() -> Invite {
        Invite::new(
            Url::parse("wss://broker.example.com/ws").unwrap(),
            SessionId::from_bytes([1; 16]),
            JoinToken::from_bytes([2; 32]),
            RoomKey::from_bytes([3; 32]),
            Some("Default Broker".into()),
            BrokerUrlPolicy::Production,
        )
        .unwrap()
    }

    #[test]
    fn invite_round_trips_broker_sid_token_and_fragment_key() {
        let expected = invite();
        let rendered = expected.to_invite_string();
        let parsed = Invite::parse(rendered.expose_secret()).unwrap();
        assert_eq!(parsed.broker_request_url(), expected.broker_request_url());
        assert_eq!(parsed.session_id(), expected.session_id());
        assert_eq!(
            parsed.join_token().expose_secret(),
            expected.join_token().expose_secret()
        );
        assert_eq!(
            parsed.room_key().expose_secret(),
            expected.room_key().expose_secret()
        );
        assert_eq!(parsed.label(), Some("Default Broker"));
        assert!(!rendered.expose_secret().contains("exp="));
    }

    #[test]
    fn legacy_expiry_field_is_rejected() {
        let rendered = invite().to_invite_string();
        let with_expiry = rendered
            .expose_secret()
            .replace("&label=", "&exp=1800000&label=");
        assert!(matches!(
            Invite::parse(&with_expiry),
            Err(ParseError::UnexpectedField)
        ));
    }

    #[test]
    fn room_key_never_enters_broker_request_url() {
        let invite = invite();
        let room_key = invite.room_key().to_base64url();
        assert!(!invite.broker_request_url().as_str().contains(&room_key[..]));
        let rendered = invite.to_invite_string();
        let query = rendered.expose_secret().split('#').next().unwrap();
        assert!(!query.contains(&room_key[..]));
    }

    #[test]
    fn invite_debug_redacts_token_and_room_key() {
        let invite = invite();
        let token = invite.join_token().to_base64url();
        let room_key = invite.room_key().to_base64url();
        let debug = format!("{invite:?}");
        assert!(!debug.contains(&token[..]));
        assert!(!debug.contains(&room_key[..]));
        assert_eq!(
            format!("{:?}", invite.to_invite_string()),
            "InviteString(<redacted>)"
        );
    }

    #[test]
    fn invite_rejects_missing_fragment_key_in_public_mode() {
        let rendered = invite().to_invite_string();
        let without_fragment = rendered.expose_secret().split('#').next().unwrap();
        assert!(matches!(
            Invite::parse(without_fragment),
            Err(ParseError::MissingField("rk"))
        ));
    }

    #[test]
    fn invite_rejects_wrong_room_key_length() {
        let rendered = invite().to_invite_string();
        let bad = rendered.expose_secret().replace(
            "&rk=AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM",
            "&rk=short",
        );
        assert!(matches!(
            Invite::parse(&bad),
            Err(ParseError::InvalidRoomKey)
        ));
    }

    #[test]
    fn invite_rejects_unknown_major_version() {
        let rendered = invite().to_invite_string();
        let current = format!("#v={SHARE_PROTOCOL_VERSION}&");
        let bad = rendered.expose_secret().replace(&current, "#v=999&");
        assert!(matches!(
            Invite::parse(&bad),
            Err(ParseError::UnsupportedVersion)
        ));
    }

    #[test]
    fn invite_rejects_duplicate_sensitive_fields() {
        let rendered = invite().to_invite_string();
        let current = format!("#v={SHARE_PROTOCOL_VERSION}&");
        let duplicate = format!("#v={SHARE_PROTOCOL_VERSION}&v={SHARE_PROTOCOL_VERSION}&");
        let bad = rendered.expose_secret().replace(&current, &duplicate);
        assert!(matches!(
            Invite::parse(&bad),
            Err(ParseError::DuplicateField("v"))
        ));
    }

    #[test]
    fn invite_rejects_oversized_input_before_url_decode() {
        let oversized = format!("muxdock://join?{}", "x".repeat(INVITE_MAX_BYTES));
        assert!(matches!(
            Invite::parse(&oversized),
            Err(ParseError::TooLong)
        ));
    }

    #[test]
    fn broker_url_rejects_userinfo_and_fragment() {
        let token = JoinToken::from_bytes([2; 32]);
        let key = RoomKey::from_bytes([3; 32]);
        assert!(matches!(
            Invite::new(
                Url::parse("wss://user:pass@broker.example.com/ws").unwrap(),
                SessionId::from_bytes([1; 16]),
                token.clone(),
                key.clone(),
                None,
                BrokerUrlPolicy::Production,
            ),
            Err(ParseError::InvalidBrokerUrl)
        ));
        assert!(matches!(
            Invite::new(
                Url::parse("wss://broker.example.com/ws#secret").unwrap(),
                SessionId::from_bytes([1; 16]),
                token,
                key,
                None,
                BrokerUrlPolicy::Production,
            ),
            Err(ParseError::InvalidBrokerUrl)
        ));
    }

    #[test]
    fn production_policy_rejects_ws_but_explicit_dev_policy_accepts_loopback() {
        let rendered = invite().to_invite_string().expose_secret().replace(
            "wss%3A%2F%2Fbroker.example.com%2Fws",
            "ws%3A%2F%2Flocalhost%3A8787%2Fws",
        );
        assert!(matches!(
            Invite::parse(&rendered),
            Err(ParseError::InsecureBroker)
        ));
        assert!(Invite::parse_with_policy(&rendered, BrokerUrlPolicy::LoopbackDevelopment).is_ok());
    }

    #[test]
    fn broker_url_parser_matches_invite_transport_policy() {
        assert!(
            parse_broker_url("wss://broker.example.com/ws", BrokerUrlPolicy::Production).is_ok()
        );
        assert!(matches!(
            parse_broker_url(
                "ws://broker.example.com/ws",
                BrokerUrlPolicy::LoopbackDevelopment
            ),
            Err(ParseError::InsecureBroker)
        ));
        assert!(
            parse_broker_url(
                "ws://127.0.0.1:8787/ws",
                BrokerUrlPolicy::LoopbackDevelopment
            )
            .is_ok()
        );
    }

    #[test]
    fn invite_parse_error_never_echoes_bearer_input() {
        let bearer = "secret-bearing-value";
        let encoded = format!("muxdock://join?token={bearer}%zz");
        let error = Invite::parse(&encoded).unwrap_err();
        assert!(!error.to_string().contains(bearer));
        assert!(!format!("{error:?}").contains(bearer));
    }

    #[test]
    fn malformed_percent_encoding_is_rejected_before_url_parse() {
        assert!(matches!(
            Invite::parse("muxdock://join?broker=wss%zz"),
            Err(ParseError::InvalidPercentEncoding)
        ));
    }
}
