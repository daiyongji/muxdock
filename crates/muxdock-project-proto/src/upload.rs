//! File uploads from a project client into the Host's project directory.
//!
//! A client sends one file as `UploadBegin`, ordered `UploadChunk`s and
//! `UploadFinish`. The Host writes it to [`UPLOAD_DIR`] inside the project,
//! the same place SSH sessions put dropped files, and answers with the
//! project-relative path the client then types into the session.

use base64::{Engine as _, engine::general_purpose::STANDARD};

/// Largest file one upload may carry, matching Live Share (ADR-0182).
pub const UPLOAD_MAX_BYTES: u64 = 100 * 1024 * 1024;
/// Raw bytes per `UploadChunk`. Base64 inside the JSON request and again
/// around the sealed frame keeps one chunk near 240 KB on the wire, well
/// inside the relay's 512 KiB message limit.
pub const UPLOAD_CHUNK_MAX_BYTES: usize = 128 * 1024;
/// Base64 length of a full chunk.
pub const UPLOAD_CHUNK_MAX_ENCODED_BYTES: usize = UPLOAD_CHUNK_MAX_BYTES.div_ceil(3) * 4;
/// Longest file name in bytes; Linux file systems allow 255.
pub const UPLOAD_NAME_MAX_BYTES: usize = 255;
/// Project-relative directory for uploaded files.
pub const UPLOAD_DIR: &str = ".muxdock/upload";

/// Turn any file name into one the Host accepts.
///
/// Path separators, control characters and whitespace become `_`, so the
/// `@path` reference the client types stays one token. The result is at most
/// [`UPLOAD_NAME_MAX_BYTES`] bytes; a shortened name keeps its extension.
#[must_use]
pub fn upload_name_for(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() || c.is_whitespace() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "file".to_owned()
    } else {
        cleaned
    };
    if cleaned.len() <= UPLOAD_NAME_MAX_BYTES {
        return cleaned;
    }
    let (stem, ext) = match cleaned.rsplit_once('.') {
        // An extension longer than a few dozen bytes is part of the name.
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 32 => (stem, Some(ext)),
        _ => (cleaned.as_str(), None),
    };
    let budget = UPLOAD_NAME_MAX_BYTES - ext.map_or(0, |ext| ext.len() + 1);
    let mut end = budget.min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    ext.map_or_else(
        || stem[..end].to_owned(),
        |ext| format!("{}.{ext}", &stem[..end]),
    )
}

/// True for a name [`upload_name_for`] would leave unchanged.
#[must_use]
pub fn valid_upload_name(name: &str) -> bool {
    !name.is_empty() && upload_name_for(name) == name
}

/// Encode one chunk for `UploadChunk::data`.
#[must_use]
pub fn encode_chunk(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Decode `UploadChunk::data`, or `None` if it is not canonical padded base64
/// of 1..=[`UPLOAD_CHUNK_MAX_BYTES`] bytes.
#[must_use]
pub fn decode_chunk(data: &str) -> Option<Vec<u8>> {
    if !valid_chunk_encoding(data) {
        return None;
    }
    let bytes = STANDARD.decode(data).ok()?;
    (!bytes.is_empty() && bytes.len() <= UPLOAD_CHUNK_MAX_BYTES).then_some(bytes)
}

/// Running SHA-256 of an upload, finished as the lowercase hex that
/// `UploadFinish` carries. Client and Host both use it.
#[derive(Default, Clone)]
pub struct UploadDigest(sha2::Sha256);

impl UploadDigest {
    pub fn update(&mut self, bytes: &[u8]) {
        sha2::Digest::update(&mut self.0, bytes);
    }
    #[must_use]
    pub fn finish(self) -> String {
        crate::crypto::encode_hex(&sha2::Digest::finalize(self.0))
    }
}

/// Cheap size and alphabet check before any allocation.
pub(crate) fn valid_chunk_encoding(data: &str) -> bool {
    !data.is_empty()
        && data.len() <= UPLOAD_CHUNK_MAX_ENCODED_BYTES
        && data.len().is_multiple_of(4)
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
}

/// A lowercase hex SHA-256 digest.
pub(crate) fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_full_chunk_fits_one_relay_message_in_both_directions() {
        use crate::{
            RELAY_FRAME_MAX_BYTES,
            api::{Command, Request},
            crypto::{ChannelContext, KeyPair, SecureChannel, random_secret},
            relay::{ClientToRelay, RelayToClient},
        };
        let host = KeyPair::generate().unwrap();
        let peer = KeyPair::generate().unwrap();
        let context = ChannelContext {
            connection_id: random_secret().unwrap(),
            peer_nonce: random_secret().unwrap(),
            host_nonce: random_secret().unwrap(),
        };
        let mut channel = SecureChannel::new_peer(&peer, &host.public_key_hex(), &context).unwrap();
        let request = Request {
            id: random_secret().unwrap(),
            command: Command::UploadChunk {
                upload_id: random_secret().unwrap(),
                offset: UPLOAD_MAX_BYTES,
                data: encode_chunk(&vec![0xff; UPLOAD_CHUNK_MAX_BYTES]),
            },
        };
        assert!(request.validate().is_ok());
        let frame = channel
            .seal(&serde_json::to_vec(&request).unwrap())
            .unwrap();
        // The relay forwards a peer frame only if its ciphertext and both
        // envelopes fit; a larger one would disconnect the uploader.
        let to_host = serde_json::to_string(&ClientToRelay::ToHost {
            frame: frame.clone(),
        })
        .unwrap();
        let from_peer = serde_json::to_string(&RelayToClient::FromPeer {
            connection_id: context.connection_id,
            frame,
        })
        .unwrap();
        assert!(
            to_host.len() < RELAY_FRAME_MAX_BYTES / 2,
            "{}",
            to_host.len()
        );
        assert!(
            from_peer.len() < RELAY_FRAME_MAX_BYTES / 2,
            "{}",
            from_peer.len()
        );
    }

    #[test]
    fn digest_is_lowercase_hex_sha256() {
        let mut digest = UploadDigest::default();
        digest.update(b"ab");
        digest.update(b"c");
        let hex = digest.finish();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(valid_sha256(&hex));
    }

    #[test]
    fn names_become_one_safe_token() {
        assert_eq!(upload_name_for("report.pdf"), "report.pdf");
        assert_eq!(upload_name_for("my report (1).pdf"), "my_report_(1).pdf");
        assert_eq!(upload_name_for("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(upload_name_for(r"C:\x\a.png"), "C:_x_a.png");
        assert_eq!(upload_name_for("a\u{1b}[2J.txt"), "a_[2J.txt");
        assert_eq!(upload_name_for("截图 2026.png"), "截图_2026.png");
        for empty in ["", "   ", ".", ".."] {
            assert_eq!(upload_name_for(empty), "file");
        }
    }

    #[test]
    fn long_names_keep_their_extension_and_a_char_boundary() {
        let name = format!("{}.png", "图".repeat(200));
        let fitted = upload_name_for(&name);
        assert!(fitted.len() <= UPLOAD_NAME_MAX_BYTES);
        assert!(
            std::path::Path::new(&fitted)
                .extension()
                .is_some_and(|ext| ext == "png")
        );
        assert!(valid_upload_name(&fitted));
        let no_ext = "x".repeat(400);
        assert_eq!(upload_name_for(&no_ext).len(), UPLOAD_NAME_MAX_BYTES);
    }

    #[test]
    fn validation_accepts_only_already_safe_names() {
        assert!(valid_upload_name("a.png"));
        for bad in ["", "a b", "a/b", "..", "a\nb", &"x".repeat(256)] {
            assert!(!valid_upload_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn chunks_round_trip_and_reject_oversize_or_malformed_data() {
        let bytes = vec![7_u8; UPLOAD_CHUNK_MAX_BYTES];
        let encoded = encode_chunk(&bytes);
        assert_eq!(encoded.len(), UPLOAD_CHUNK_MAX_ENCODED_BYTES);
        assert_eq!(decode_chunk(&encoded).unwrap(), bytes);
        assert!(decode_chunk(&encode_chunk(&vec![0; UPLOAD_CHUNK_MAX_BYTES + 1])).is_none());
        assert!(decode_chunk("").is_none());
        assert!(decode_chunk("abc").is_none());
        assert!(decode_chunk("ab!=").is_none());
    }
}
