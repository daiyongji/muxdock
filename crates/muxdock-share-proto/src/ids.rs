use crate::error::{IdParseError, RandomError};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, hash::Hash};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const ID_BYTES: usize = 16;
const SECRET_BYTES: usize = 32;
const ID_BASE64_LEN: usize = 22;
const SECRET_BASE64_LEN: usize = 43;

macro_rules! public_id {
    ($name:ident) => {
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name([u8; ID_BYTES]);

        impl $name {
            #[must_use]
            pub const fn from_bytes(bytes: [u8; ID_BYTES]) -> Self {
                Self(bytes)
            }

            /// Generate an identifier from the operating-system random source.
            ///
            /// # Errors
            ///
            /// Returns [`RandomError`] if the random source fails.
            pub fn generate() -> Result<Self, RandomError> {
                let mut bytes = [0_u8; ID_BYTES];
                getrandom::fill(&mut bytes)?;
                Ok(Self(bytes))
            }

            #[must_use]
            pub const fn as_bytes(&self) -> &[u8; ID_BYTES] {
                &self.0
            }

            #[must_use]
            pub fn to_base64url(self) -> String {
                URL_SAFE_NO_PAD.encode(self.0)
            }

            /// Parse one canonical unpadded base64url identifier.
            ///
            /// # Errors
            ///
            /// Returns [`IdParseError`] for an invalid width, encoding, or
            /// non-canonical spelling.
            pub fn parse_base64url(encoded: &str) -> Result<Self, IdParseError> {
                decode_fixed::<ID_BYTES, ID_BASE64_LEN>(encoded).map(Self)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.to_base64url())
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_tuple(stringify!($name))
                    .field(&self.to_base64url())
                    .finish()
            }
        }

        impl Serialize for $name {
            fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
            where
                S: Serializer,
            {
                serializer.serialize_str(&self.to_base64url())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let encoded = String::deserialize(deserializer)?;
                Self::parse_base64url(&encoded).map_err(de::Error::custom)
            }
        }
    };
}

public_id!(SessionId);
public_id!(ClientId);
public_id!(TransferId);
public_id!(SnapshotId);
public_id!(RequestId);

#[derive(Clone, Zeroize, ZeroizeOnDrop)]
struct Secret32([u8; SECRET_BYTES]);

impl Secret32 {
    const fn new(bytes: [u8; SECRET_BYTES]) -> Self {
        Self(bytes)
    }

    fn generate() -> Result<Self, RandomError> {
        let mut bytes = [0_u8; SECRET_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(Self(bytes))
    }

    const fn expose_secret(&self) -> &[u8; SECRET_BYTES] {
        &self.0
    }

    fn to_base64url(&self) -> Zeroizing<String> {
        Zeroizing::new(URL_SAFE_NO_PAD.encode(self.0.as_slice()))
    }

    fn parse_base64url(encoded: &str) -> Result<Self, IdParseError> {
        decode_fixed::<SECRET_BYTES, SECRET_BASE64_LEN>(encoded).map(Self)
    }
}

/// Broker-visible bearer capability used to join one room.
#[derive(Clone)]
pub struct JoinToken(Secret32);

impl JoinToken {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; SECRET_BYTES]) -> Self {
        Self(Secret32::new(bytes))
    }

    /// Generate a bearer token from the operating-system random source.
    ///
    /// # Errors
    ///
    /// Returns [`RandomError`] if the random source fails.
    pub fn generate() -> Result<Self, RandomError> {
        Secret32::generate().map(Self)
    }

    #[must_use]
    pub const fn expose_secret(&self) -> &[u8; SECRET_BYTES] {
        self.0.expose_secret()
    }

    #[must_use]
    pub fn to_base64url(&self) -> Zeroizing<String> {
        self.0.to_base64url()
    }

    /// Parse one canonical unpadded base64url bearer token.
    ///
    /// # Errors
    ///
    /// Returns [`IdParseError`] for an invalid width, encoding, or
    /// non-canonical spelling.
    pub fn parse_base64url(encoded: &str) -> Result<Self, IdParseError> {
        Secret32::parse_base64url(encoded).map(Self)
    }
}

impl fmt::Debug for JoinToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JoinToken(<redacted>)")
    }
}

impl Serialize for JoinToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_base64url())
    }
}

impl<'de> Deserialize<'de> for JoinToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = Zeroizing::new(String::deserialize(deserializer)?);
        Self::parse_base64url(&encoded).map_err(de::Error::custom)
    }
}

/// Broker-visible bearer capability used only to resume a suspended host room.
///
/// This token is never included in viewer invites and is held only by the host
/// process for the lifetime of the share.
#[derive(Clone)]
pub struct HostResumeToken(Secret32);

impl HostResumeToken {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; SECRET_BYTES]) -> Self {
        Self(Secret32::new(bytes))
    }

    /// Generate a bearer token from the operating-system random source.
    ///
    /// # Errors
    ///
    /// Returns [`RandomError`] if the random source fails.
    pub fn generate() -> Result<Self, RandomError> {
        Secret32::generate().map(Self)
    }

    #[must_use]
    pub const fn expose_secret(&self) -> &[u8; SECRET_BYTES] {
        self.0.expose_secret()
    }

    #[must_use]
    pub fn to_base64url(&self) -> Zeroizing<String> {
        self.0.to_base64url()
    }

    /// Parse one canonical unpadded base64url host-resume token.
    ///
    /// # Errors
    ///
    /// Returns [`IdParseError`] for an invalid width, encoding, or
    /// non-canonical spelling.
    pub fn parse_base64url(encoded: &str) -> Result<Self, IdParseError> {
        Secret32::parse_base64url(encoded).map(Self)
    }
}

impl fmt::Debug for HostResumeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HostResumeToken(<redacted>)")
    }
}

impl Serialize for HostResumeToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_base64url())
    }
}

impl<'de> Deserialize<'de> for HostResumeToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let encoded = Zeroizing::new(String::deserialize(deserializer)?);
        Self::parse_base64url(&encoded).map_err(de::Error::custom)
    }
}

/// Per-room end-to-end encryption key, never serialized into broker frames.
#[derive(Clone)]
pub struct RoomKey(Secret32);

impl RoomKey {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; SECRET_BYTES]) -> Self {
        Self(Secret32::new(bytes))
    }

    /// Generate a room key from the operating-system random source.
    ///
    /// # Errors
    ///
    /// Returns [`RandomError`] if the random source fails.
    pub fn generate() -> Result<Self, RandomError> {
        Secret32::generate().map(Self)
    }

    #[must_use]
    pub const fn expose_secret(&self) -> &[u8; SECRET_BYTES] {
        self.0.expose_secret()
    }

    #[must_use]
    pub fn to_base64url(&self) -> Zeroizing<String> {
        self.0.to_base64url()
    }

    /// Parse one canonical unpadded base64url room key.
    ///
    /// # Errors
    ///
    /// Returns [`IdParseError`] for an invalid width, encoding, or
    /// non-canonical spelling.
    pub fn parse_base64url(encoded: &str) -> Result<Self, IdParseError> {
        Secret32::parse_base64url(encoded).map(Self)
    }
}

impl fmt::Debug for RoomKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RoomKey(<redacted>)")
    }
}

fn decode_fixed<const N: usize, const ENCODED_LEN: usize>(
    encoded: &str,
) -> Result<[u8; N], IdParseError> {
    if encoded.len() != ENCODED_LEN {
        return Err(IdParseError::InvalidLength);
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| IdParseError::InvalidEncoding)?;
    let bytes: [u8; N] = decoded
        .try_into()
        .map_err(|_| IdParseError::InvalidLength)?;
    if URL_SAFE_NO_PAD.encode(bytes) != encoded {
        return Err(IdParseError::NonCanonical);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{ClientId, HostResumeToken, JoinToken, RoomKey, SessionId, SnapshotId, TransferId};

    #[test]
    fn fixed_width_ids_use_canonical_base64url() {
        let id = SessionId::from_bytes([0x5a; 16]);
        let encoded = id.to_base64url();
        assert_eq!(encoded.len(), 22);
        assert!(!encoded.contains('='));
        assert_eq!(SessionId::parse_base64url(&encoded).unwrap(), id);
    }

    #[test]
    fn every_public_id_round_trips() {
        let encoded = SessionId::from_bytes([7; 16]).to_base64url();
        assert_eq!(
            SessionId::parse_base64url(&encoded).unwrap().as_bytes(),
            &[7; 16]
        );

        let client = ClientId::from_bytes([8; 16]);
        assert_eq!(
            ClientId::parse_base64url(&client.to_base64url()).unwrap(),
            client
        );
        let transfer = TransferId::from_bytes([9; 16]);
        assert_eq!(
            TransferId::parse_base64url(&transfer.to_base64url()).unwrap(),
            transfer
        );
        let snapshot = SnapshotId::from_bytes([10; 16]);
        assert_eq!(
            SnapshotId::parse_base64url(&snapshot.to_base64url()).unwrap(),
            snapshot
        );
    }

    #[test]
    fn secret_ids_use_redacted_debug() {
        let token = JoinToken::from_bytes([0x11; 32]);
        let resume_token = HostResumeToken::from_bytes([0x12; 32]);
        let key = RoomKey::from_bytes([0x22; 32]);
        assert_eq!(format!("{token:?}"), "JoinToken(<redacted>)");
        assert_eq!(format!("{resume_token:?}"), "HostResumeToken(<redacted>)");
        assert_eq!(format!("{key:?}"), "RoomKey(<redacted>)");
        assert!(!format!("{token:?}").contains(&token.to_base64url()[..]));
        assert!(!format!("{resume_token:?}").contains(&resume_token.to_base64url()[..]));
    }

    #[test]
    fn generated_ids_tokens_and_keys_have_required_lengths() {
        let sid = SessionId::generate().unwrap();
        let token = JoinToken::generate().unwrap();
        let resume_token = HostResumeToken::generate().unwrap();
        let key = RoomKey::generate().unwrap();
        assert_eq!(sid.as_bytes().len(), 16);
        assert_eq!(token.expose_secret().len(), 32);
        assert_eq!(resume_token.expose_secret().len(), 32);
        assert_eq!(key.expose_secret().len(), 32);
        assert_ne!(token.expose_secret(), key.expose_secret());
        assert_ne!(resume_token.expose_secret(), token.expose_secret());
    }

    #[test]
    fn secret_serde_is_canonical_and_redacted_on_error() {
        let token = JoinToken::from_bytes([0x33; 32]);
        let encoded = serde_json::to_string(&token).unwrap();
        assert!(!encoded.contains('='));
        let decoded: JoinToken = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.expose_secret(), token.expose_secret());

        let resume_token = HostResumeToken::from_bytes([0x44; 32]);
        let resume_encoded = serde_json::to_string(&resume_token).unwrap();
        let resume_decoded: HostResumeToken = serde_json::from_str(&resume_encoded).unwrap();
        assert_eq!(resume_decoded.expose_secret(), resume_token.expose_secret());

        let error = serde_json::from_str::<JoinToken>("\"not-a-token\"")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("not-a-token"));
        let resume_error = serde_json::from_str::<HostResumeToken>("\"not-a-resume-token\"")
            .unwrap_err()
            .to_string();
        assert!(!resume_error.contains("not-a-resume-token"));
    }
}
