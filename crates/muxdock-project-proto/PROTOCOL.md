# Shared project protocol v1

This protocol is separate from single-session Live Share v9. The relay endpoint
is `/projects/v1/ws`. JSON enums use `type` and snake-case variant names.
Handshake `HostHello` and `Join` carry `version: 1`; unsupported versions fail
before registration. Project, participant, invitation, command and terminal
content is only sent inside encrypted frames.

## Host registration

1. Host sends `host_hello {version,public_key}`.
2. Relay sends `challenge {ephemeral_public_key,challenge}` from a fresh P-256
   key and 32 cryptographically random bytes. Challenges are one-use.
3. Host sends `host_proof {proof}`. Proof is base64 HMAC-SHA256 over the binding
   below. A successful relay response is `host_ready {host_id}`.

Public keys are uncompressed 65-byte SEC1 (`04 || X || Y`) lowercase hex. Host
ID is lowercase hex SHA256 of those bytes. Identity private keys must be stored
with owner-only access; neither private keys nor encrypted API secrets implement
Debug. Relay authorization proves routing identity, not project authorization.

Proof binding = UTF8 `muxdock-project/host-proof/v1` + NUL + host public bytes +
relay ephemeral public bytes + raw 32-byte challenge. Key is HKDF-SHA256 with
ECDH(host private, relay ephemeral public) as IKM, SHA256(binding) as salt and
UTF8 `muxdock-project/host-proof/v1` + NUL as info. HMAC authenticates binding.

## Peer channel

1. Peer creates a fresh 32-byte `peer_nonce`, sends
   `join {version,host_id,device_public_key,peer_nonce}`.
2. Relay allocates random 32-byte `connection_id`, sends peer `peer_ready` and
   Host `peer_joined {connection_id,device_public_key,peer_nonce}`.
3. Host creates a fresh 32-byte `host_nonce` and sends
   `to_peer_hello {connection_id,host_nonce}`; relay forwards `host_hello
   {host_nonce}` to the peer. Host rejects/replaces duplicate active IDs rather
   than merging authentication state. Peer accepts exactly one Host hello.
4. Peer and Host construct a new SecureChannel. The first authenticated command
   is `join_project`, `reconnect` or `admin_auth`. No authority is inherited from
   a routing ID, nickname, response body or earlier connection.

Connection IDs and both endpoint nonces use 64-character hex. Fresh nonces from
both endpoints prevent an untrusted relay recreating an earlier channel even
if it reuses its routing ID. A reconnect must recreate both endpoint nonces,
keys, sequence counters and authorization state.

Only a registered Host may send `list_peers`; the relay replies with
`peer_list {connection_ids}` scoped to that Host's current registration
generation. This bounded snapshot reconciles any best-effort `peer_left` notices
lost during backpressure. A peer cannot query the directory. Dropping a full
snapshot or peer-lifecycle notice must never disconnect the authoritative Host.

Binding = UTF8 `muxdock-project/data/v1` + NUL + SHA256(host public bytes) + host
public bytes + device public bytes + connection ID bytes + peer nonce bytes +
Host nonce bytes. Each component after the domain has fixed length.

Both directional keys use ECDH(host private, device public), HKDF-SHA256 with
salt SHA256(binding), and distinct info strings `host-to-peer` or `peer-to-host`.
Each direction starts sequence 0 and accepts strictly the next expected sequence.
AAD = binding + direction byte (1 Host-to-peer, 0 peer-to-Host) + 8-byte unsigned
big-endian sequence. AES-256-GCM uses a fresh random 12-byte nonce per frame,
with the 16-byte authentication tag appended to ciphertext. Wire frame:
`{seq,nonce,ciphertext}`, standard base64 for nonce and ciphertext. Failed
authentication never advances the receive counter. Reconnect before 2^32 frames.

Static ECDH is authenticated by the invite-pinned Host key and registered device
capability. On its own (a classical channel, see below) it does not provide
forward secrecy after an identity-key compromise.
TLS is still required for remote relay/browser endpoints; local loopback `ws`/
`http` is supported for development. Browser client code itself must come from a
trusted origin; a compromised page serving the client can access its credentials.
Web Crypto primitives match the [W3C API](https://www.w3.org/TR/WebCryptoAPI/).
`tests/webcrypto-v1.json` is independently reproduced with Node Web Crypto by
`node tests/verify-webcrypto.mjs`; Rust tests check these exact bytes.

## Hybrid post-quantum upgrade

Current endpoints start both nonces with the 16-byte UTF-8 tag
`mxpq-mlkem768-v1` (hex `6d7870712d6d6c6b656d3736382d7631`) followed by 16
random bytes. The upgrade runs exactly when both nonces carry the tag; an
endpoint whose peer did not tag its nonce keeps the classical channel above, so
older Hosts and clients still interoperate. Nonces are part of the binding, so
a relay that removes or adds a tag changes the keys and the first frame fails
authentication: the channel fails closed instead of downgrading. The relay
protocol and invitations are unchanged.

1. Right after `to_peer_hello`, the Host sends its first frame (sequence 0,
   classical keys) with plaintext
   `{"type":"hybrid_offer","ephemeral_public_key":…,"encapsulation_key":…}`:
   a fresh P-256 key (130 hex characters) and a fresh ML-KEM-768 encapsulation
   key (standard base64 of 1184 bytes, FIPS 203). The Host sends nothing else
   on that connection until the answer arrives.
2. The peer's first frame (sequence 0, classical keys) is
   `{"type":"hybrid_answer","ephemeral_public_key":…,"ciphertext":…}`: its own
   fresh P-256 key and the ML-KEM-768 ciphertext (standard base64 of 1088
   bytes) encapsulated to the offered key. The peer rejects any other first Host
   frame; the Host disconnects a peer whose first frame is not a valid answer.
   Unknown fields are rejected.
3. Both sides compute
   transcript = UTF8 `muxdock-project/hybrid/v1` + NUL + classical binding +
   Host ephemeral public bytes (65) + encapsulation key (1184) + peer ephemeral
   public bytes (65) + ciphertext (1088), and
   IKM = ECDH(static identity keys) + ECDH(ephemeral keys) + ML-KEM shared
   secret, 32 bytes each.
4. Directional keys are HKDF-SHA256 over IKM with salt SHA256(transcript) and
   the info strings `host-to-peer` / `peer-to-host`. The new binding (AAD
   prefix) is UTF8 `muxdock-project/hybrid/v1` + NUL + SHA256(transcript).
   Both sequences restart at 0; framing, AAD layout and limits are unchanged.

Ephemeral keys are generated per connection and dropped after the upgrade, so
recorded traffic stays confidential after a later identity-key compromise and
against a future quantum computer (ML-KEM), and remains confidential against
classical attacks if ML-KEM were broken (ephemeral and static ECDH).
Authentication is still the static P-256 identities. `tests/hybrid-v1.json` is
the Rust reference (`write_hybrid_fixture` regenerates it); the browser's
ML-KEM encapsulation (`web/mlkem.js`) and upgrade reproduce it in
`web/tests/hybrid.test.mjs`.

## Commands, events and limits

Encrypted client JSON is `Request {id,command}`. Encrypted Host JSON is either
`{type:"response",response:{id,result:{Ok:ApiResult}}}` (or `{Err:ApiError}`), or
`{type:"event",event:Event}`. All API discriminators use snake case. IDs are
opaque strings, with locally generated request IDs correlated only against
outstanding requests. `api.rs` is the exhaustive schema and validation table.

Host must call `Request::validate`, then authorize against its authenticated
connection before touching PTY or persistent data. Session writes check session,
run ID and control generation. A stale request cannot target a replacement run.
`SessionDto.controller_connection_id` identifies the exact currently controlling
connection, alongside the participant ID. Clients compare it with their own
handshake connection ID; two connections using one device identity are not both
controllers. The field defaults to absent for safe decoding of older stored DTOs.
`operation_id` deduplicates session lifecycle changes; clients never automatically
resubmit ambiguous timed-out operations.

Encrypted JSON plaintext limit: 12 MiB minus 4096 bytes. Relay WebSocket limit:
512 KiB including JSON/base64 overhead. Large Host responses use
`to_peer_chunk {connection_id,seq,nonce,total_len,offset,chunk}`;
the relay forwards `from_host_chunk` with the same fields except connection ID.
`total_len` and `offset` measure the complete base64 ciphertext's ASCII bytes;
each `chunk` is at most 64 KiB and ends on a base64 boundary. The Host's splitter
is lazy and only owns one piece at a time. Peers keep one bounded incomplete
frame, reject gaps/overlap/interleaving/header changes and clear it on errors or
disconnect. Only the completed original `SealedFrame` enters AEAD/replay
validation. Declared totals do not cause upfront allocations. Small frames keep
the existing `to_peer`/`from_host` envelope. Peer-to-Host commands remain bounded
single frames. Atomic input limit: 64 KiB. IDs: 128 bytes;
nickname: 96 bytes; title: 256 bytes; directory: 8192 bytes. Terminal size is
1..500 columns by 1..300 rows. These protocol bounds supplement Host quotas.

Bootstrap events carry `SnapshotPayload`: existing validated postcard/zlib
format, SHA256, compressed/decoded sizes and standard base64 compressed bytes.
The existing codec enforces 8 MiB compressed / 64 MiB decoded and validates
terminal state. Native callers use `SnapshotPayload::encode/decode`. Terminal
events carry the exact `session_id`, `run_id` and terminal sequence to prevent
cross-run reuse and detect output gaps; transport backpressure must disconnect
rather than discard terminal frames. Reattach obtains a fresh bootstrap.

Invite JSON is URL-safe unpadded base64 in `/projects#invite=...`; it includes
version, broker_url, pinned host_public_key, project_id and invite_secret.
Invitation parsing rejects query parameters, credentials, non-loopback plaintext
endpoints and unsupported versions. Fragments are not sent in HTTP requests.
