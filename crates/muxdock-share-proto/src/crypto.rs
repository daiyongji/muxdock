use crate::{error::RandomError, ids::RoomKey};
use chacha20poly1305::{
    XChaCha20Poly1305,
    aead::{Aead, KeyInit, Payload, array::Array},
};
use std::{error::Error as StdError, fmt};
use zeroize::{Zeroize, Zeroizing};

/// XChaCha20-Poly1305 nonce width.
pub const NONCE_BYTES: usize = 24;

/// Detached nonce bytes carried by one sealed envelope.
pub type Nonce = [u8; NONCE_BYTES];

/// Encryption or authentication failure without secret-bearing diagnostics.
#[derive(Debug)]
pub enum CryptoError {
    Random(RandomError),
    Authentication,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Random(error) => write!(f, "{error}"),
            Self::Authentication => f.write_str("sealed payload authentication failed"),
        }
    }
}

impl StdError for CryptoError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Random(error) => Some(error),
            Self::Authentication => None,
        }
    }
}

impl From<RandomError> for CryptoError {
    fn from(value: RandomError) -> Self {
        Self::Random(value)
    }
}

/// Encrypt one plaintext with a fresh operating-system random nonce.
///
/// # Errors
///
/// Returns [`CryptoError::Random`] if the operating-system random source
/// fails, or [`CryptoError::Authentication`] if encryption cannot complete.
pub fn seal(
    room_key: &RoomKey,
    aad: &[u8],
    plaintext: &[u8],
) -> Result<(Nonce, Vec<u8>), CryptoError> {
    let mut nonce = [0_u8; NONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(RandomError::from)?;
    let ciphertext = seal_with_nonce(room_key, &nonce, aad, plaintext)?;
    Ok((nonce, ciphertext))
}

/// Authenticate and decrypt one ciphertext.
///
/// # Errors
///
/// Returns [`CryptoError::Authentication`] when the key, nonce, AAD, tag, or
/// ciphertext does not authenticate.
pub fn open(
    room_key: &RoomKey,
    nonce: &Nonce,
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let mut key = Array(*room_key.expose_secret());
    let nonce = Array(*nonce);
    let cipher = XChaCha20Poly1305::new(&key);
    key.as_mut_slice().zeroize();
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| CryptoError::Authentication)
}

pub(crate) fn seal_with_nonce(
    room_key: &RoomKey,
    nonce: &Nonce,
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let mut key = Array(*room_key.expose_secret());
    let nonce = Array(*nonce);
    let cipher = XChaCha20Poly1305::new(&key);
    key.as_mut_slice().zeroize();
    cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::Authentication)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{CryptoError, open, seal, seal_with_nonce};
    use crate::ids::RoomKey;

    #[test]
    fn xchacha_round_trip_authenticates_aad() {
        let key = RoomKey::from_bytes([7; 32]);
        let nonce = [9; 24];
        let ciphertext = seal_with_nonce(&key, &nonce, b"header", b"payload").unwrap();
        assert_eq!(
            open(&key, &nonce, b"header", &ciphertext)
                .unwrap()
                .as_slice(),
            b"payload"
        );
        assert!(matches!(
            open(&key, &nonce, b"changed", &ciphertext),
            Err(CryptoError::Authentication)
        ));
    }

    #[test]
    fn wrong_room_key_or_tampered_ciphertext_fails() {
        let key = RoomKey::from_bytes([1; 32]);
        let wrong_key = RoomKey::from_bytes([2; 32]);
        let nonce = [3; 24];
        let mut ciphertext = seal_with_nonce(&key, &nonce, b"aad", b"payload").unwrap();

        assert!(matches!(
            open(&wrong_key, &nonce, b"aad", &ciphertext),
            Err(CryptoError::Authentication)
        ));
        ciphertext[0] ^= 1;
        assert!(matches!(
            open(&key, &nonce, b"aad", &ciphertext),
            Err(CryptoError::Authentication)
        ));
    }

    #[test]
    fn nonce_generation_does_not_reuse_fixture_values() {
        let key = RoomKey::from_bytes([4; 32]);
        let (first, _) = seal(&key, b"aad", b"first").unwrap();
        let (second, _) = seal(&key, b"aad", b"second").unwrap();
        assert_ne!(first, [0; 24]);
        assert_ne!(second, [0; 24]);
        assert_ne!(first, second);
    }
}
