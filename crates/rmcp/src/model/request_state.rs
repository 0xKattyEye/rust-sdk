//! Integrity protection for SEP-2322 `requestState`.
//!
//! In the multi round-trip request (MRTR) flow, a server places an opaque
//! `requestState` string in an [`InputRequiredResult`](super::InputRequiredResult)
//! and the client echoes it back verbatim on retry. From the server's point of
//! view the echoed value is **untrusted, attacker-controlled input**: a client
//! can send back anything it likes. Per SEP-2322, a server that lets
//! `requestState` influence authorization, resource access, or business logic
//! MUST protect its integrity and reject values that fail verification.
//!
//! [`RequestStateCodec`] provides an opt-in way to do this. It seals a payload
//! into an opaque string with an HMAC-SHA256 tag and opens it again, rejecting
//! any value that was forged or tampered with.
//!
//! To follow the spec's replay-prevention guidance without hand-rolling the
//! checks, the codec supports two bindings via [`SealOptions`]:
//!
//! * **Associated data** — arbitrary context (e.g. the authenticated principal
//!   plus a digest of the originating request) that is mixed into the tag but
//!   not stored in the token. [`open_with`](RequestStateCodec::open_with) only
//!   succeeds when the caller supplies the same context, so a value cannot be
//!   replayed by a different principal or against a different request. This is
//!   *fail-closed*: forgetting to pass the context makes verification fail.
//! * **TTL** — a relative expiry stamped into the token; opening a value past
//!   its expiry fails with [`RequestStateError::Expired`].
//!
//! Single-use/nonce enforcement (for one-time redemptions) still has to be done
//! server-side, as the spec notes.
//!
//! This helper is only about *integrity*, not *confidentiality*: the sealed
//! payload is signed, not encrypted, so it is base64url-readable by anyone. Do
//! not put secrets in it.
//!
//! Using the codec is entirely optional. A server that keeps its state
//! server-side, or that does not trust `requestState` for anything security
//! sensitive, can keep building the string by hand via
//! [`InputRequiredResult::from_request_state`](super::InputRequiredResult::from_request_state).
//!
//! # Examples
//!
//! ```
//! use rmcp::model::{RequestStateCodec, SealOptions};
//! # fn main() -> Result<(), rmcp::model::RequestStateError> {
//!
//! // Derive the key from a per-process secret; keep it out of client reach.
//! let codec = RequestStateCodec::try_new(b"a-32-byte-or-longer-secret-key!!!")?;
//!
//! // Bind the state to the caller and the originating request.
//! let context = b"user:alice|tools/call:weather";
//! let sealed = codec.seal_with(
//!     b"step=2",
//!     &SealOptions::new().associated_data(context),
//! );
//!
//! // On retry the client echoes `sealed` back untouched; the server re-derives
//! // the same context and opens it.
//! let opened = codec.open_with(&sealed, context)?;
//! assert_eq!(opened, b"step=2");
//!
//! // A different principal (different context) is rejected.
//! assert!(codec.open_with(&sealed, b"user:bob|tools/call:weather").is_err());
//! # Ok(())
//! # }
//! ```

use std::{
    collections::{HashMap, hash_map::Entry},
    time::Duration,
};

use base64::{DecodeSliceError, Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::Hmac;
#[cfg(test)]
use hmac::{KeyInit, Mac};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Sha256, block_api::compress256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

type HmacSha256 = Hmac<Sha256>;

/// SHA-256 initial hash values (FIPS 180-4 §5.3.3).
const SHA256_IV: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// HMAC-SHA256 tag length in bytes.
const TAG_LEN: usize = 32;

/// Unpadded base64url length of a 32-byte HMAC-SHA256 tag (`ceil(32 / 3) * 4 = 43`).
const ENCODED_TAG_LEN: usize = 43;

/// Stack buffer size for `decode_slice` of `tag_b64`: `ceil(43 / 4) * 3 = 33`.
const TAG_DECODE_BUF_LEN: usize = 33;

/// Stack buffer size for `decode_slice` of `kid_b64`: `ceil(340 / 4) * 3 + 3 = 258`.
const KID_DECODE_BUF_LEN: usize = 258;

/// Precomputed HMAC-SHA256 ipad/opad chaining states (after compressing the
/// initial key block and any fixed protocol prefix). Stored as raw words so
/// `Drop` wipes all key-derived state via `Zeroize` in safe Rust without
/// requiring extra crate features.
struct PreparedHmac {
    ipad: Sha256State,
    opad_state: [u32; 8],
}

impl Drop for PreparedHmac {
    fn drop(&mut self) {
        self.ipad.wipe();
        self.opad_state.zeroize();
    }
}

impl Clone for PreparedHmac {
    fn clone(&self) -> Self {
        Self {
            ipad: self.ipad.clone(),
            opad_state: self.opad_state,
        }
    }
}

impl PreparedHmac {
    fn from_key(key: &[u8]) -> Self {
        let mut key_block = [0u8; 64];
        if key.len() > 64 {
            let mut hashed = Self::sha256_oneshot(key);
            key_block[..32].copy_from_slice(&hashed);
            hashed.zeroize();
        } else {
            key_block[..key.len()].copy_from_slice(key);
        }

        let mut ipad_block = [0u8; 64];
        let mut opad_block = [0u8; 64];
        for i in 0..64 {
            ipad_block[i] = key_block[i] ^ 0x36;
            opad_block[i] = key_block[i] ^ 0x5c;
        }
        key_block.zeroize();

        let mut ipad_state = SHA256_IV;
        compress256(&mut ipad_state, &[ipad_block]);
        ipad_block.zeroize();

        let mut opad_state = SHA256_IV;
        compress256(&mut opad_state, &[opad_block]);
        opad_block.zeroize();

        Self {
            ipad: Sha256State {
                state: ipad_state,
                block: [0u8; 64],
                buf_len: 0,
                total_bytes: 64,
            },
            opad_state,
        }
    }

    fn from_key_with_domain(key: &[u8], domain: &[u8]) -> Self {
        let mut prepared = Self::from_key(key);
        prepared.ipad.update(domain);
        prepared
    }

    fn from_key_with_domain_v2(key: &[u8], kid: &[u8]) -> Self {
        let mut prepared = Self::from_key(key);
        prepared.ipad.update(DOMAIN_V2);
        prepared.ipad.update(&(kid.len() as u64).to_be_bytes());
        prepared.ipad.update(kid);
        prepared
    }

    #[inline(always)]
    fn start_inner(&self) -> Sha256State {
        self.ipad.clone()
    }

    #[inline]
    fn finalize_inner(&self, mut inner: Sha256State) -> [u8; TAG_LEN] {
        let mut inner_hash = inner.finalize();
        inner.state.zeroize();
        let mut outer_state = self.opad_state;
        let mut outer_block = [0u8; 64];
        outer_block[..TAG_LEN].copy_from_slice(&inner_hash);
        inner_hash.zeroize();
        outer_block[TAG_LEN] = 0x80;
        // Total outer message length is 64 (opad) + 32 (inner_hash) = 96 bytes = 768 bits.
        outer_block[56..64].copy_from_slice(&768u64.to_be_bytes());
        compress256(&mut outer_state, &[outer_block]);
        outer_block[..TAG_LEN].zeroize();
        let mut out = [0u8; TAG_LEN];
        for (i, word) in outer_state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        outer_state.zeroize();
        out
    }

    fn sha256_oneshot(data: &[u8]) -> [u8; 32] {
        let mut state = Sha256State {
            state: SHA256_IV,
            block: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        };
        state.update(data);
        let out = state.finalize();
        state.state.zeroize();
        out
    }

    #[inline]
    fn mac_rs1(&self, associated_data: &[u8], body: &[&[u8]]) -> [u8; TAG_LEN] {
        let mut inner = self.start_inner();
        inner.update(&(associated_data.len() as u64).to_be_bytes());
        inner.update(associated_data);
        for chunk in body {
            inner.update(chunk);
        }
        self.finalize_inner(inner)
    }

    #[inline]
    fn mac_rs2(&self, associated_data: &[u8], body: &[&[u8]]) -> [u8; TAG_LEN] {
        let mut inner = self.start_inner();
        inner.update(&(associated_data.len() as u64).to_be_bytes());
        inner.update(associated_data);
        for chunk in body {
            inner.update(chunk);
        }
        self.finalize_inner(inner)
    }

    #[inline]
    fn verify_rs1(&self, associated_data: &[u8], body: &[&[u8]], tag: &[u8]) -> bool {
        let computed = self.mac_rs1(associated_data, body);
        constant_time_eq_32(&computed, tag)
    }

    #[inline]
    fn verify_rs2(&self, associated_data: &[u8], body: &[&[u8]], tag: &[u8]) -> bool {
        let computed = self.mac_rs2(associated_data, body);
        constant_time_eq_32(&computed, tag)
    }
}

/// Constant-time 32-byte tag equality via `hmac::digest::CtOutput`.
#[inline]
fn constant_time_eq_32(computed: &[u8; TAG_LEN], candidate: &[u8]) -> bool {
    let Ok(candidate_arr): Result<[u8; TAG_LEN], _> = candidate.try_into() else {
        return false;
    };
    let expected = hmac::digest::CtOutput::<HmacSha256>::new((*computed).into());
    let actual = hmac::digest::CtOutput::<HmacSha256>::new(candidate_arr.into());
    expected == actual
}

/// Lightweight single-pass SHA-256 state that compresses full 64-byte chunks
/// directly with `sha2::block_api::compress256` (using runtime SHA-NI when
/// available) and avoids intermediate heap allocations.
struct Sha256State {
    state: [u32; 8],
    block: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Clone for Sha256State {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            state: self.state,
            block: self.block,
            buf_len: self.buf_len,
            total_bytes: self.total_bytes,
        }
    }
}

impl Sha256State {
    #[inline]
    fn wipe(&mut self) {
        self.state.zeroize();
        self.block.zeroize();
        self.buf_len = 0;
        self.total_bytes = 0;
    }

    #[inline]
    fn update(&mut self, mut data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.block[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len < 64 {
                return;
            }
            compress256(&mut self.state, &[self.block]);
            self.total_bytes += 64;
            self.buf_len = 0;
        }

        if data.len() >= 64 {
            let (blocks, rem) = data.as_chunks::<64>();
            compress256(&mut self.state, blocks);
            self.total_bytes += (blocks.len() as u64) * 64;
            data = rem;
        }

        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    #[inline]
    fn finalize(&mut self) -> [u8; 32] {
        let bit_len = (self.total_bytes + self.buf_len as u64) * 8;
        self.block[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.block[self.buf_len..64].fill(0);
            compress256(&mut self.state, &[self.block]);
            self.block[..56].fill(0);
        } else {
            self.block[self.buf_len..56].fill(0);
        }
        self.block[56..64].copy_from_slice(&bit_len.to_be_bytes());
        compress256(&mut self.state, &[self.block]);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

#[derive(Clone)]
struct Rs1FallbackKey {
    kid: String,
    mac: PreparedHmac,
}

#[derive(Clone)]
struct ActiveRingKey {
    kid: String,
    kid_b64: String,
    mac_v2: PreparedHmac,
}

#[derive(Clone)]
enum RingSealMode {
    Rs1 { kid: String, mac: PreparedHmac },
    Rs2(ActiveRingKey),
}

const VERSION_V1: &str = "rs1";

const VERSION_V2: &str = "rs2";

/// Domain-separation label mixed into the HMAC so a `requestState` tag can never
/// be confused with an HMAC computed for some other purpose using the same key.
const DOMAIN_V1: &[u8] = b"rmcp/mrtr/request-state/v1";

/// Domain-separation label for keyed request-state tags.
const DOMAIN_V2: &[u8] = b"rmcp/mrtr/request-state/v2";

/// Length of the big-endian expiry prefix (unix milliseconds) stored at the
/// front of every sealed body. `0` means "no expiry".
const EXPIRY_LEN: usize = 8;

const MAX_KID_LEN: usize = 255;

/// Maximum unpadded base64url length for [`MAX_KID_LEN`] bytes.
const MAX_ENCODED_KID_LEN: usize = 340;

/// Errors returned when constructing or configuring a
/// [`RequestStateCodec`], or when processing a sealed value.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RequestStateError {
    /// The signing key is shorter than [`RequestStateCodec::MIN_KEY_LENGTH`].
    #[error(
        "request state signing key is too short: expected at least {minimum} bytes, got {actual}"
    )]
    KeyTooShort { minimum: usize, actual: usize },

    /// The value is not a well-formed sealed request state (wrong prefix or
    /// missing sections).
    #[error("request state is malformed or uses an unsupported format")]
    MalformedFormat,

    /// A section of the value was not valid base64url.
    #[error("request state is not valid base64url")]
    InvalidEncoding,

    /// The HMAC tag did not match; the value was forged, tampered with, or
    /// opened with the wrong associated data.
    #[error("request state failed integrity verification")]
    IntegrityCheckFailed,

    /// The value carried a TTL that has already elapsed.
    #[error("request state has expired")]
    Expired,

    /// The token names (or, for rs1, requires) a key this codec does not hold.
    #[error("request state was sealed with an unknown key")]
    UnknownKeyId,

    /// The decoded rs2 key id was empty, too long, or not valid UTF-8.
    #[error("request state contains an invalid key identifier")]
    InvalidKeyId,

    /// An invalid keyring configuration; the message is diagnostic only.
    #[error("invalid keyring configuration: {0}")]
    InvalidKeyring(&'static str),

    /// The sealed payload could not be serialized to JSON.
    #[error("failed to serialize request state payload: {0}")]
    Serialization(#[source] serde_json::Error),

    /// The opened payload could not be deserialized from JSON.
    #[error("failed to deserialize request state payload: {0}")]
    Deserialization(#[source] serde_json::Error),
}

/// Options controlling how a value is sealed by [`RequestStateCodec`].
///
/// Defaults to no associated data and no expiry, which is equivalent to the
/// bare [`seal`](RequestStateCodec::seal) / [`open`](RequestStateCodec::open)
/// methods.
#[derive(Clone, Copy, Debug, Default)]
pub struct SealOptions<'a> {
    associated_data: &'a [u8],
    ttl: Option<Duration>,
}

impl<'a> SealOptions<'a> {
    /// Creates empty options (no associated data, no expiry).
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the sealed value to `associated_data`. The same bytes must be
    /// supplied to [`open_with`](RequestStateCodec::open_with); the data is
    /// authenticated but not stored in the token.
    ///
    /// Use this to bind the state to the authenticated principal and/or the
    /// originating request (e.g. method name plus a digest of its parameters).
    pub fn associated_data(mut self, associated_data: &'a [u8]) -> Self {
        self.associated_data = associated_data;
        self
    }

    /// Sets a relative time-to-live after which opening the value fails with
    /// [`RequestStateError::Expired`].
    pub fn ttl(mut self, ttl: Duration) -> Self {
        self.ttl = Some(ttl);
        self
    }
}

/// A keyed codec for integrity-protected SEP-2322 `requestState` values.
///
/// [`new`](Self::new) preserves `rs1`; [`new_with_keyring`](Self::new_with_keyring)
/// emits `rs2`.
/// Use [`with_rs1_signing`](Self::with_rs1_signing) and
/// [`with_rs1_fallback`](Self::with_rs1_fallback) for rolling migrations.
///
/// Use [`try_new`](Self::try_new) and
/// [`new_with_keyring`](Self::new_with_keyring) to require at least
/// [`MIN_KEY_LENGTH`](Self::MIN_KEY_LENGTH) bytes of high-entropy key material.
/// Configure the same keys on every replica. Stored key material is zeroized
/// when the codec is dropped.
///
/// Values are authenticated, not encrypted; key ids and payloads remain
/// readable. Retain old keys until every value they signed has expired.
///
/// # Key rotation
///
/// Rotate in stages so every replica can open states emitted by its peers:
///
/// ```
/// # use rmcp::model::{RequestStateCodec, RequestStateError};
/// # fn main() -> Result<(), RequestStateError> {
/// let old_key = b"old-request-state-key-at-least-32b".as_slice();
/// let new_key = b"new-request-state-key-at-least-32b".as_slice();
/// let keys = [("old", old_key), ("new", new_key)];
///
/// // 1. Deploy both keys, but continue emitting rs1 with the old key.
/// let transitional = RequestStateCodec::new_with_keyring("new", keys)?
///     .with_rs1_signing("old")?;
///
/// // 2. Emit rs2 with the new key, while accepting in-flight rs1 values.
/// let promoted = RequestStateCodec::new_with_keyring("new", keys)?
///     .with_rs1_fallback("old")?;
///
/// let old_state = transitional.seal(b"old state");
/// assert_eq!(promoted.open(&old_state)?, b"old state");
/// let new_state = promoted.seal(b"new state");
/// assert_eq!(transitional.open(&new_state)?, b"new state");
///
/// // 3. After old values expire, remove the old key.
/// let retired = RequestStateCodec::new_with_keyring("new", [("new", new_key)])?;
/// assert_eq!(retired.open(&new_state)?, b"new state");
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct RequestStateCodec {
    keys: Keys,
}

#[derive(Clone)]
struct RingKeyEntry {
    mac_v2: PreparedHmac,
    mac_v1: PreparedHmac,
}

#[derive(Clone)]
enum Keys {
    Single(PreparedHmac),
    Ring {
        keys: HashMap<String, RingKeyEntry>,
        seal_mode: RingSealMode,
        rs1_fallbacks: Vec<Rs1FallbackKey>,
    },
}

impl std::fmt::Debug for RequestStateCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never leak signing or verification keys through Debug output.
        match &self.keys {
            Keys::Single(_) => f
                .debug_struct("RequestStateCodec")
                .field("mode", &"single")
                .field("key", &"<redacted>")
                .finish(),
            Keys::Ring {
                keys,
                seal_mode,
                rs1_fallbacks,
            } => {
                let mut ds = f.debug_struct("RequestStateCodec");
                ds.field("mode", &"ring")
                    .field("key_count", &keys.len())
                    .field("keys", &"<redacted>");
                match seal_mode {
                    RingSealMode::Rs1 { kid, .. } => {
                        ds.field("seal_mode", &format_args!("Rs1 {{ key_id: {kid:?} }}"));
                    }
                    RingSealMode::Rs2(active) => {
                        ds.field(
                            "seal_mode",
                            &format_args!("Rs2 {{ key_id: {:?} }}", active.kid),
                        );
                    }
                }
                struct FallbackIds<'a>(&'a [Rs1FallbackKey]);
                impl std::fmt::Debug for FallbackIds<'_> {
                    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.debug_list()
                            .entries(self.0.iter().map(|entry| &entry.kid))
                            .finish()
                    }
                }
                ds.field("rs1_fallbacks", &FallbackIds(rs1_fallbacks))
                    .finish()
            }
        }
    }
}

impl RequestStateCodec {
    /// Minimum accepted signing-key length in bytes.
    pub const MIN_KEY_LENGTH: usize = 32;

    /// Creates a legacy single-key codec that seals and opens `rs1` values
    /// without validating the signing-key length.
    #[deprecated(
        since = "3.1.4",
        note = "use RequestStateCodec::try_new to enforce the minimum signing-key length"
    )]
    pub fn new(key: impl Into<Vec<u8>>) -> Self {
        Self::new_unchecked(key)
    }

    /// Creates a codec without validating the signing-key length.
    ///
    /// Prefer [`try_new`](Self::try_new) unless the key length has already been
    /// validated.
    pub fn new_unchecked(key: impl Into<Vec<u8>>) -> Self {
        let key = Zeroizing::new(key.into());
        Self {
            keys: Keys::Single(PreparedHmac::from_key_with_domain(&key, DOMAIN_V1)),
        }
    }

    /// Creates a legacy single-key codec after validating its signing-key length.
    ///
    /// # Errors
    ///
    /// Returns [`RequestStateError::KeyTooShort`] when `key` contains fewer
    /// than [`MIN_KEY_LENGTH`](Self::MIN_KEY_LENGTH) bytes.
    pub fn try_new(key: impl Into<Vec<u8>>) -> Result<Self, RequestStateError> {
        let key = Zeroizing::new(key.into());
        Self::validate_key_length(&key)?;
        Ok(Self {
            keys: Keys::Single(PreparedHmac::from_key_with_domain(&key, DOMAIN_V1)),
        })
    }

    /// Creates a keyring codec that seals `rs2` with `active_kid`.
    ///
    /// All configured keys can open matching `rs2` values. Legacy `rs1` values
    /// require [`with_rs1_fallback`](Self::with_rs1_fallback) or
    /// [`with_rs1_signing`](Self::with_rs1_signing).
    /// Key ids are case-sensitive UTF-8 strings of 1 to 255 bytes.
    ///
    /// # Errors
    ///
    /// Returns [`RequestStateError::KeyTooShort`] if a configured key contains
    /// fewer than [`MIN_KEY_LENGTH`](Self::MIN_KEY_LENGTH) bytes. Returns
    /// [`RequestStateError::InvalidKeyring`] if the keyring is empty, contains
    /// duplicate or invalid key ids, or does not contain `active_kid`.
    pub fn new_with_keyring<K, V>(
        active_kid: impl Into<String>,
        keys: impl IntoIterator<Item = (K, V)>,
    ) -> Result<Self, RequestStateError>
    where
        K: Into<String>,
        V: Into<Vec<u8>>,
    {
        let mut ring = HashMap::new();
        for (kid, key) in keys {
            let kid = kid.into();
            let key = Zeroizing::new(key.into());
            Self::validate_config_kid(&kid)?;
            Self::validate_key_length(&key)?;
            let mac_v2 = PreparedHmac::from_key_with_domain_v2(&key, kid.as_bytes());
            let mac_v1 = PreparedHmac::from_key_with_domain(&key, DOMAIN_V1);
            match ring.entry(kid) {
                Entry::Vacant(entry) => {
                    entry.insert(RingKeyEntry { mac_v2, mac_v1 });
                }
                Entry::Occupied(_) => {
                    return Err(RequestStateError::InvalidKeyring("duplicate key id"));
                }
            }
        }

        if ring.is_empty() {
            return Err(RequestStateError::InvalidKeyring(
                "keyring must contain at least one key",
            ));
        }

        let active_kid = active_kid.into();
        Self::validate_config_kid(&active_kid)?;
        let active_entry = ring
            .get(&active_kid)
            .ok_or(RequestStateError::InvalidKeyring(
                "active key id is not present in the keyring",
            ))?;
        let active_key = ActiveRingKey {
            kid_b64: URL_SAFE_NO_PAD.encode(active_kid.as_bytes()),
            mac_v2: active_entry.mac_v2.clone(),
            kid: active_kid,
        };

        Ok(Self {
            keys: Keys::Ring {
                keys: ring,
                seal_mode: RingSealMode::Rs2(active_key),
                rs1_fallbacks: Vec::new(),
            },
        })
    }

    /// Uses `kid` to sign legacy `rs1` values during a rolling migration.
    /// The codec accepts its own `rs1` output and configured `rs2` values.
    ///
    /// # Errors
    ///
    /// Returns [`RequestStateError::InvalidKeyring`] when called on a single-key
    /// codec, or if the keyring does not contain `kid`.
    pub fn with_rs1_signing(mut self, kid: impl AsRef<str>) -> Result<Self, RequestStateError> {
        let kid = kid.as_ref();
        match &mut self.keys {
            Keys::Single(_) => Err(RequestStateError::InvalidKeyring(
                "rs1 transitional signing requires a keyring",
            )),
            Keys::Ring {
                keys,
                seal_mode,
                rs1_fallbacks,
            } => {
                let entry = keys.get(kid).ok_or(RequestStateError::InvalidKeyring(
                    "rs1 signing key id is not present in the keyring",
                ))?;

                let mac = entry.mac_v1.clone();
                let kid_owned = kid.to_owned();
                if !rs1_fallbacks.iter().any(|existing| existing.kid == kid) {
                    rs1_fallbacks.push(Rs1FallbackKey {
                        kid: kid_owned.clone(),
                        mac: mac.clone(),
                    });
                }
                *seal_mode = RingSealMode::Rs1 {
                    kid: kid_owned,
                    mac,
                };
                Ok(self)
            }
        }
    }

    /// Accepts legacy `rs1` values signed with `kid`.
    /// Adding the same id more than once has no effect; remove fallbacks after
    /// old values have drained.
    ///
    /// # Errors
    ///
    /// Returns [`RequestStateError::InvalidKeyring`] when called on a single-key
    /// codec, or if the keyring does not contain `kid`.
    pub fn with_rs1_fallback(mut self, kid: impl AsRef<str>) -> Result<Self, RequestStateError> {
        let kid = kid.as_ref();
        match &mut self.keys {
            Keys::Single(_) => Err(RequestStateError::InvalidKeyring(
                "rs1 fallbacks require a keyring",
            )),
            Keys::Ring {
                keys,
                rs1_fallbacks,
                ..
            } => {
                let entry = keys.get(kid).ok_or(RequestStateError::InvalidKeyring(
                    "rs1 fallback key id is not present in the keyring",
                ))?;
                if !rs1_fallbacks.iter().any(|existing| existing.kid == kid) {
                    rs1_fallbacks.push(Rs1FallbackKey {
                        kid: kid.to_owned(),
                        mac: entry.mac_v1.clone(),
                    });
                }
                Ok(self)
            }
        }
    }

    /// Seals raw bytes into an opaque, integrity-protected string suitable for
    /// use as `requestState`.
    pub fn seal(&self, payload: &[u8]) -> String {
        self.seal_with(payload, &SealOptions::default())
    }

    /// Seals raw bytes with [`SealOptions`] (associated data and/or TTL).
    pub fn seal_with(&self, payload: &[u8], options: &SealOptions<'_>) -> String {
        self.seal_at(payload, options, Self::now_ms())
    }

    /// Seals a serializable value by encoding it as JSON before sealing.
    ///
    /// # Errors
    ///
    /// Returns [`RequestStateError::Serialization`] if `value` cannot be encoded
    /// as JSON.
    pub fn seal_json<T: Serialize>(&self, value: &T) -> Result<String, RequestStateError> {
        self.seal_json_with(value, &SealOptions::default())
    }

    /// Seals a serializable value with [`SealOptions`].
    ///
    /// # Errors
    ///
    /// Returns [`RequestStateError::Serialization`] if `value` cannot be encoded
    /// as JSON.
    pub fn seal_json_with<T: Serialize>(
        &self,
        value: &T,
        options: &SealOptions<'_>,
    ) -> Result<String, RequestStateError> {
        let payload = serde_json::to_vec(value).map_err(RequestStateError::Serialization)?;
        Ok(self.seal_with(&payload, options))
    }

    /// Opens a sealed value that was sealed without associated data, verifying
    /// its integrity and expiry and returning the original bytes.
    ///
    /// # Errors
    ///
    /// See [`open_with`](Self::open_with).
    pub fn open(&self, sealed: &str) -> Result<Vec<u8>, RequestStateError> {
        self.open_with(sealed, &[])
    }

    /// Opens a sealed value, verifying its integrity against `associated_data`
    /// and checking its expiry.
    ///
    /// `associated_data` must match the bytes passed to
    /// [`SealOptions::associated_data`] when the value was sealed (use `&[]` for
    /// values sealed without it).
    ///
    /// # Errors
    ///
    /// Returns a [`RequestStateError`] if the value is malformed, cannot be
    /// verified, names an unavailable key, or has expired.
    ///
    /// Applications MUST map all token-opening failures to a single
    /// client-facing error and reserve the detailed variants for internal
    /// diagnostics.
    pub fn open_with(
        &self,
        sealed: &str,
        associated_data: &[u8],
    ) -> Result<Vec<u8>, RequestStateError> {
        self.open_at(sealed, associated_data, Self::now_ms())
    }

    /// Opens a sealed value (no associated data) and deserializes its JSON
    /// payload.
    ///
    /// # Errors
    ///
    /// See [`open_json_with`](Self::open_json_with).
    pub fn open_json<T: DeserializeOwned>(&self, sealed: &str) -> Result<T, RequestStateError> {
        self.open_json_with(sealed, &[])
    }

    /// Opens a sealed value against `associated_data` and deserializes its JSON
    /// payload.
    ///
    /// # Errors
    ///
    /// Returns the same integrity, expiry, and format errors as
    /// [`open_with`](Self::open_with), plus [`RequestStateError::Deserialization`]
    /// if the payload is not valid JSON for `T`.
    pub fn open_json_with<T: DeserializeOwned>(
        &self,
        sealed: &str,
        associated_data: &[u8],
    ) -> Result<T, RequestStateError> {
        let payload = self.open_with(sealed, associated_data)?;
        serde_json::from_slice(&payload).map_err(RequestStateError::Deserialization)
    }

    fn seal_at(&self, payload: &[u8], options: &SealOptions<'_>, now_ms: i64) -> String {
        let expiry = match options.ttl {
            Some(ttl) => now_ms.saturating_add(ttl.as_millis().min(i64::MAX as u128) as i64),
            None => 0,
        };
        let expiry_bytes = expiry.to_be_bytes();
        let body_len = EXPIRY_LEN + payload.len();

        match &self.keys {
            Keys::Single(mac) => Self::seal_rs1(
                mac,
                options.associated_data,
                &expiry_bytes,
                payload,
                body_len,
            ),
            Keys::Ring { seal_mode, .. } => match seal_mode {
                RingSealMode::Rs1 { mac, .. } => Self::seal_rs1(
                    mac,
                    options.associated_data,
                    &expiry_bytes,
                    payload,
                    body_len,
                ),
                RingSealMode::Rs2(active) => Self::seal_rs2(
                    &active.kid_b64,
                    &active.mac_v2,
                    options.associated_data,
                    &expiry_bytes,
                    payload,
                    body_len,
                ),
            },
        }
    }

    fn open_at(
        &self,
        sealed: &str,
        associated_data: &[u8],
        now_ms: i64,
    ) -> Result<Vec<u8>, RequestStateError> {
        match sealed.split_once('.') {
            Some((VERSION_V1, _)) => self.open_rs1_at(sealed, associated_data, now_ms),
            Some((VERSION_V2, _)) => self.open_rs2_at(sealed, associated_data, now_ms),
            _ => Err(RequestStateError::MalformedFormat),
        }
    }

    #[inline]
    fn seal_rs1(
        mac: &PreparedHmac,
        associated_data: &[u8],
        expiry_bytes: &[u8; EXPIRY_LEN],
        payload: &[u8],
        body_len: usize,
    ) -> String {
        let tag = if payload.is_empty() {
            mac.mac_rs1(associated_data, &[expiry_bytes])
        } else {
            let bridge = [expiry_bytes[6], expiry_bytes[7], payload[0]];
            mac.mac_rs1(
                associated_data,
                &[&expiry_bytes[..6], &bridge, &payload[1..]],
            )
        };

        let total_len = VERSION_V1.len() + 2 + b64_encoded_len(body_len) + ENCODED_TAG_LEN;
        let mut out = vec![0u8; total_len];
        out[..3].copy_from_slice(b"rs1");
        out[3] = b'.';
        let pos = Self::encode_body_into(expiry_bytes, payload, &mut out, 4);
        out[pos] = b'.';
        encode_b64_exact(&tag, &mut out[pos + 1..]);
        String::from_utf8(out).expect("base64url output is valid ASCII")
    }

    #[inline]
    fn seal_rs2(
        kid_b64: &str,
        mac: &PreparedHmac,
        associated_data: &[u8],
        expiry_bytes: &[u8; EXPIRY_LEN],
        payload: &[u8],
        body_len: usize,
    ) -> String {
        let tag = if payload.is_empty() {
            mac.mac_rs2(associated_data, &[expiry_bytes])
        } else {
            let bridge = [expiry_bytes[6], expiry_bytes[7], payload[0]];
            mac.mac_rs2(
                associated_data,
                &[&expiry_bytes[..6], &bridge, &payload[1..]],
            )
        };

        let prefix_len = VERSION_V2.len() + 2 + kid_b64.len();
        let total_len = prefix_len + 1 + b64_encoded_len(body_len) + ENCODED_TAG_LEN;
        let mut out = vec![0u8; total_len];
        out[..3].copy_from_slice(b"rs2");
        out[3] = b'.';
        out[4..4 + kid_b64.len()].copy_from_slice(kid_b64.as_bytes());
        out[4 + kid_b64.len()] = b'.';
        let pos = Self::encode_body_into(expiry_bytes, payload, &mut out, prefix_len);
        out[pos] = b'.';
        encode_b64_exact(&tag, &mut out[pos + 1..]);
        String::from_utf8(out).expect("base64url output is valid ASCII")
    }

    /// Encodes `expiry_bytes || payload` directly into `out[start..]` without
    /// allocating an intermediate `body` buffer, returning the end offset.
    /// Because `EXPIRY_LEN == 8 == 6 + 2`, the first 6 bytes align on a 3-byte
    /// base64 quantum and the remaining 2 bytes combine cleanly with the first
    /// payload byte.
    #[inline]
    fn encode_body_into(
        expiry_bytes: &[u8; EXPIRY_LEN],
        payload: &[u8],
        out: &mut [u8],
        start: usize,
    ) -> usize {
        let mut pos = start;
        encode_b64_exact(&expiry_bytes[..6], &mut out[pos..pos + 8]);
        pos += 8;
        if payload.is_empty() {
            encode_b64_exact(&expiry_bytes[6..8], &mut out[pos..pos + 3]);
            pos += 3;
        } else {
            let bridge = [expiry_bytes[6], expiry_bytes[7], payload[0]];
            encode_b64_exact(&bridge, &mut out[pos..pos + 4]);
            pos += 4;
            let rest = &payload[1..];
            if !rest.is_empty() {
                let rest_b64_len = b64_encoded_len(rest.len());
                encode_b64_exact(rest, &mut out[pos..pos + rest_b64_len]);
                pos += rest_b64_len;
            }
        }
        pos
    }

    fn open_rs1_at(
        &self,
        sealed: &str,
        associated_data: &[u8],
        now_ms: i64,
    ) -> Result<Vec<u8>, RequestStateError> {
        let Some((body_b64, tag_b64)) = split_rs1(sealed) else {
            return Err(RequestStateError::MalformedFormat);
        };

        match &self.keys {
            Keys::Single(_) => {}
            Keys::Ring { rs1_fallbacks, .. } if rs1_fallbacks.is_empty() => {
                return Err(RequestStateError::UnknownKeyId);
            }
            Keys::Ring { .. } => {}
        }

        let tag = decode_tag(tag_b64)?;
        let (expiry, payload) = decode_body_zero_copy(body_b64, |chunks| match &self.keys {
            Keys::Single(mac) => mac.verify_rs1(associated_data, chunks, &tag),
            Keys::Ring { rs1_fallbacks, .. } => {
                // Try every fallback so timing does not identify the matching key.
                let mut verified = false;
                for entry in rs1_fallbacks {
                    verified |= entry.mac.verify_rs1(associated_data, chunks, &tag);
                }
                verified
            }
        })?;

        check_expiry(expiry, now_ms)?;
        Ok(payload)
    }

    fn open_rs2_at(
        &self,
        sealed: &str,
        associated_data: &[u8],
        now_ms: i64,
    ) -> Result<Vec<u8>, RequestStateError> {
        let Some((kid_b64, body_b64, tag_b64)) = split_rs2(sealed) else {
            return Err(RequestStateError::MalformedFormat);
        };

        let mac = match &self.keys {
            Keys::Single(_) => return Err(RequestStateError::UnknownKeyId),
            Keys::Ring {
                keys, seal_mode, ..
            } => {
                if let RingSealMode::Rs2(active) = seal_mode
                    && kid_b64 == active.kid_b64
                {
                    &active.mac_v2
                } else {
                    if kid_b64.len() > MAX_ENCODED_KID_LEN {
                        return Err(RequestStateError::InvalidKeyId);
                    }
                    let mut kid_buf = [0u8; KID_DECODE_BUF_LEN];
                    let kid_len = decode_slice_exact(kid_b64, &mut kid_buf)?;
                    if kid_len == 0 || kid_len > MAX_KID_LEN {
                        return Err(RequestStateError::InvalidKeyId);
                    }
                    let kid = std::str::from_utf8(&kid_buf[..kid_len])
                        .map_err(|_| RequestStateError::InvalidKeyId)?;
                    &keys.get(kid).ok_or(RequestStateError::UnknownKeyId)?.mac_v2
                }
            }
        };

        let tag = decode_tag(tag_b64)?;
        let (expiry, payload) = decode_body_zero_copy(body_b64, |chunks| {
            mac.verify_rs2(associated_data, chunks, &tag)
        })?;

        check_expiry(expiry, now_ms)?;
        Ok(payload)
    }

    #[cfg(test)]
    fn mac_v1(key: &[u8], associated_data: &[u8], body: &[u8]) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
        mac.update(DOMAIN_V1);
        mac.update(&(associated_data.len() as u64).to_be_bytes());
        mac.update(associated_data);
        mac.update(body);
        mac
    }

    #[cfg(test)]
    fn mac_v2(key: &[u8], kid: &[u8], associated_data: &[u8], body: &[u8]) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
        mac.update(DOMAIN_V2);
        mac.update(&(kid.len() as u64).to_be_bytes());
        mac.update(kid);
        mac.update(&(associated_data.len() as u64).to_be_bytes());
        mac.update(associated_data);
        mac.update(body);
        mac
    }

    fn validate_key_length(key: &[u8]) -> Result<(), RequestStateError> {
        if key.len() < Self::MIN_KEY_LENGTH {
            return Err(RequestStateError::KeyTooShort {
                minimum: Self::MIN_KEY_LENGTH,
                actual: key.len(),
            });
        }
        Ok(())
    }

    fn validate_config_kid(kid: &str) -> Result<(), RequestStateError> {
        if kid.is_empty() {
            return Err(RequestStateError::InvalidKeyring(
                "key id must not be empty",
            ));
        }
        if kid.len() > MAX_KID_LEN {
            return Err(RequestStateError::InvalidKeyring(
                "key id exceeds 255 UTF-8 bytes",
            ));
        }
        Ok(())
    }

    fn now_ms() -> i64 {
        crate::time::now_unix_millis()
    }
}

#[inline]
fn b64_encoded_len(len: usize) -> usize {
    (len / 3) * 4
        + match len % 3 {
            0 => 0,
            1 => 2,
            _ => 3,
        }
}

#[inline]
fn split_rs1(sealed: &str) -> Option<(&str, &str)> {
    let rest = sealed.strip_prefix(VERSION_V1)?.strip_prefix('.')?;
    let (body_b64, tag_b64) = rest.split_once('.')?;
    if tag_b64.contains('.') {
        return None;
    }
    Some((body_b64, tag_b64))
}

#[inline]
fn split_rs2(sealed: &str) -> Option<(&str, &str, &str)> {
    let rest = sealed.strip_prefix(VERSION_V2)?.strip_prefix('.')?;
    let (kid_b64, rest) = rest.split_once('.')?;
    let (body_b64, tag_b64) = rest.split_once('.')?;
    if tag_b64.contains('.') {
        return None;
    }
    Some((kid_b64, body_b64, tag_b64))
}

#[inline]
fn decode_slice_exact(input: &str, out: &mut [u8]) -> Result<usize, RequestStateError> {
    if input.len() % 4 == 1 {
        return Err(RequestStateError::InvalidEncoding);
    }
    URL_SAFE_NO_PAD
        .decode_slice(input, out)
        .map_err(|err| match err {
            DecodeSliceError::DecodeError(_) => RequestStateError::InvalidEncoding,
            DecodeSliceError::OutputSliceTooSmall => RequestStateError::MalformedFormat,
        })
}

#[inline]
fn decode_tag(tag_b64: &str) -> Result<[u8; TAG_LEN], RequestStateError> {
    let mut buf = [0u8; TAG_DECODE_BUF_LEN];
    match URL_SAFE_NO_PAD.decode_slice(tag_b64, &mut buf) {
        Ok(TAG_LEN) => {
            let mut tag = [0u8; TAG_LEN];
            tag.copy_from_slice(&buf[..TAG_LEN]);
            Ok(tag)
        }
        Ok(_) => Err(RequestStateError::IntegrityCheckFailed),
        Err(DecodeSliceError::DecodeError(_)) => Err(RequestStateError::InvalidEncoding),
        Err(DecodeSliceError::OutputSliceTooSmall) => {
            // Preserve exact error precedence for oversized invalid base64.
            URL_SAFE_NO_PAD
                .decode(tag_b64)
                .map_err(|_| RequestStateError::InvalidEncoding)?;
            Err(RequestStateError::IntegrityCheckFailed)
        }
    }
}

#[inline]
fn encode_b64_exact(input: &[u8], out: &mut [u8]) {
    let written = URL_SAFE_NO_PAD
        .encode_slice(input, out)
        .expect("output slice is sized to exact base64url length");
    debug_assert_eq!(written, b64_encoded_len(input.len()));
}

#[inline]
fn b64_decoded_len(len: usize) -> usize {
    (len / 4) * 3
        + match len % 4 {
            0 => 0,
            2 => 1,
            3 => 2,
            _ => 0,
        }
}

/// Decodes `body_b64 = expiry(8B) || payload` directly into a single exact-size
/// payload `Vec<u8>` (no second allocation or `memmove`), verifies the HMAC over
/// the logical `expiry || payload` bytes, and returns `(expiry, payload)`.
#[inline]
fn decode_body_zero_copy(
    body_b64: &str,
    verify: impl FnOnce(&[&[u8]]) -> bool,
) -> Result<(i64, Vec<u8>), RequestStateError> {
    if body_b64.len() % 4 == 1 {
        return Err(RequestStateError::InvalidEncoding);
    }
    let body_len = b64_decoded_len(body_b64.len());

    if body_len < EXPIRY_LEN {
        let mut short_buf = [0u8; 12];
        let written = decode_slice_exact(body_b64, &mut short_buf)?;
        if !verify(&[&short_buf[..written]]) {
            return Err(RequestStateError::IntegrityCheckFailed);
        }
        return Err(RequestStateError::MalformedFormat);
    }

    let payload_len = body_len - EXPIRY_LEN;
    let mut head_buf = [0u8; 9];
    let head_written = decode_slice_exact(&body_b64[..8], &mut head_buf)?;
    debug_assert_eq!(head_written, 6);

    let mut expiry = [0u8; EXPIRY_LEN];
    expiry[..6].copy_from_slice(&head_buf[..6]);

    if payload_len == 0 {
        // `body_b64[8..]` has 11 chars; `decoded_len_estimate(11) == 6`.
        let mut tail_buf = [0u8; 6];
        let tail_written = decode_slice_exact(&body_b64[8..], &mut tail_buf)?;
        debug_assert_eq!(tail_written, 2);
        expiry[6..8].copy_from_slice(&tail_buf[..2]);
        if !verify(&[&expiry]) {
            return Err(RequestStateError::IntegrityCheckFailed);
        }
        return Ok((i64::from_be_bytes(expiry), Vec::new()));
    }

    // `payload_len >= 1`: `body_b64[8..12]` is a full 4-char quantum decoding
    // to `[expiry[6], expiry[7], payload[0]]`; `decoded_len_estimate(4) == 6`.
    let mut bridge = [0u8; 6];
    let bridge_written = decode_slice_exact(&body_b64[8..12], &mut bridge)?;
    debug_assert_eq!(bridge_written, 3);
    expiry[6] = bridge[0];
    expiry[7] = bridge[1];

    let rest_b64 = &body_b64[12..];
    let mut payload = vec![0u8; payload_len];
    payload[0] = bridge[2];

    if rest_b64.is_empty() {
        debug_assert_eq!(payload_len, 1);
        if !verify(&[&expiry[..6], &bridge[..3]]) {
            return Err(RequestStateError::IntegrityCheckFailed);
        }
        return Ok((i64::from_be_bytes(expiry), payload));
    }

    // Decode `rest_b64` into `&mut payload[1..]` with exact capacity (`payload_len`).
    // `base64::Engine::decode_slice` requires output length >= `(n / 4 + 1) * 3`,
    // so for `rest_b64.len() >= 8` we split off a 4..=7 char tail aligned on a
    // 4-char boundary: the remaining `4m`-char bulk decodes directly into
    // `&mut payload[1..]` (which has `3m + tail_exact >= 3m + 3` bytes).
    let rest_written = if rest_b64.len() < 8 {
        let mut tail_buf = [0u8; 9];
        let written = decode_slice_exact(rest_b64, &mut tail_buf)?;
        payload[1..1 + written].copy_from_slice(&tail_buf[..written]);
        written
    } else {
        let rem = rest_b64.len() % 4;
        let tail_chars = if rem == 0 { 4 } else { rem + 4 };
        let (bulk_b64, tail_b64) = rest_b64.split_at(rest_b64.len() - tail_chars);
        let bulk_written = decode_slice_exact(bulk_b64, &mut payload[1..])?;
        let mut tail_buf = [0u8; 9];
        let tail_written = decode_slice_exact(tail_b64, &mut tail_buf)?;
        payload[1 + bulk_written..1 + bulk_written + tail_written]
            .copy_from_slice(&tail_buf[..tail_written]);
        bulk_written + tail_written
    };
    debug_assert_eq!(1 + rest_written, payload_len);

    if !verify(&[&expiry[..6], &bridge[..3], &payload[1..]]) {
        return Err(RequestStateError::IntegrityCheckFailed);
    }
    Ok((i64::from_be_bytes(expiry), payload))
}

#[inline]
fn check_expiry(expiry: i64, now_ms: i64) -> Result<(), RequestStateError> {
    if expiry != 0 && now_ms > expiry {
        return Err(RequestStateError::Expired);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_new_accepts_key_at_minimum_length() {
        let result = RequestStateCodec::try_new(vec![0; RequestStateCodec::MIN_KEY_LENGTH]);

        assert!(result.is_ok(), "unexpected result: {result:?}");
    }

    #[test]
    fn try_new_rejects_key_below_minimum_length() {
        let actual = RequestStateCodec::MIN_KEY_LENGTH - 1;
        let error = RequestStateCodec::try_new(vec![0; actual]).unwrap_err();

        assert!(
            matches!(
                &error,
                RequestStateError::KeyTooShort {
                    minimum: RequestStateCodec::MIN_KEY_LENGTH,
                    actual: error_actual,
                } if *error_actual == actual
            ),
            "unexpected error: {error}"
        );
    }

    #[test]
    #[allow(deprecated)]
    fn new_accepts_short_key_for_backward_compatibility() {
        let codec = RequestStateCodec::new(b"key".to_vec());

        assert_eq!(codec.open(&codec.seal(b"state")).unwrap(), b"state");
    }

    #[test]
    fn seal_open_roundtrips_bytes() {
        let codec =
            RequestStateCodec::try_new(b"test-key-test-key-test-key-32byte".to_vec()).unwrap();
        let sealed = codec.seal(b"hello world");
        assert!(sealed.starts_with("rs1."));
        assert_eq!(codec.open(&sealed).unwrap(), b"hello world");
    }

    #[test]
    fn seal_open_roundtrips_json() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct State {
            tool: String,
            round: u32,
        }
        let codec =
            RequestStateCodec::try_new(b"another-strong-signing-key-here!!".to_vec()).unwrap();
        let state = State {
            tool: "weather".into(),
            round: 3,
        };
        let sealed = codec.seal_json(&state).unwrap();
        let opened: State = codec.open_json(&sealed).unwrap();
        assert_eq!(opened, state);
    }

    #[test]
    fn empty_payload_roundtrips() {
        let codec =
            RequestStateCodec::try_new(b"empty-payload-test-signing-key!!".to_vec()).unwrap();
        let sealed = codec.seal(b"");
        assert_eq!(codec.open(&sealed).unwrap(), b"");
    }

    #[test]
    fn tampered_payload_is_rejected() {
        let codec =
            RequestStateCodec::try_new(b"signing-key-signing-key-signing!!".to_vec()).unwrap();
        let sealed = codec.seal(b"amount=100");

        // Replace the body section but keep the original tag.
        let mut parts: Vec<&str> = sealed.split('.').collect();
        let forged_body = URL_SAFE_NO_PAD.encode(b"amount=999");
        parts[1] = &forged_body;
        let forged = parts.join(".");

        assert!(matches!(
            codec.open(&forged),
            Err(RequestStateError::IntegrityCheckFailed)
        ));
    }

    #[test]
    fn different_key_is_rejected() {
        let signer =
            RequestStateCodec::try_new(b"the-real-signing-key-value-here!!".to_vec()).unwrap();
        let attacker =
            RequestStateCodec::try_new(b"a-totally-different-forged-key!!!".to_vec()).unwrap();
        let sealed = signer.seal(b"trusted");
        assert!(matches!(
            attacker.open(&sealed),
            Err(RequestStateError::IntegrityCheckFailed)
        ));
    }

    #[test]
    fn appended_bytes_are_rejected() {
        let codec =
            RequestStateCodec::try_new(b"key-key-key-key-key-key-key-key!!".to_vec()).unwrap();
        let mut sealed = codec.seal(b"state");
        sealed.push('x');
        assert!(codec.open(&sealed).is_err());
    }

    #[test]
    fn unsupported_version_is_malformed() {
        let codec =
            RequestStateCodec::try_new(b"wrong-version-test-signing-key!!".to_vec()).unwrap();
        let sealed = codec.seal(b"state");
        let bumped = sealed.replacen("rs1.", "rs3.", 1);
        assert!(matches!(
            codec.open(&bumped),
            Err(RequestStateError::MalformedFormat)
        ));
    }

    #[test]
    fn missing_sections_are_malformed() {
        let codec =
            RequestStateCodec::try_new(b"missing-sections-test-signing-key".to_vec()).unwrap();
        assert!(matches!(
            codec.open("rs1"),
            Err(RequestStateError::MalformedFormat)
        ));
        assert!(matches!(
            codec.open("rs1.onlybody"),
            Err(RequestStateError::MalformedFormat)
        ));
        assert!(matches!(
            codec.open("rs1.a.b.c"),
            Err(RequestStateError::MalformedFormat)
        ));
    }

    #[test]
    fn non_base64_sections_are_invalid_encoding() {
        let codec =
            RequestStateCodec::try_new(b"invalid-base64-test-signing-key!!".to_vec()).unwrap();
        assert!(matches!(
            codec.open("rs1.!!!!.!!!!"),
            Err(RequestStateError::InvalidEncoding)
        ));
    }

    #[test]
    fn debug_does_not_leak_key() {
        let codec =
            RequestStateCodec::try_new(b"super-secret-key-super-secret-key!!".to_vec()).unwrap();
        let rendered = format!("{codec:?}");
        assert!(!rendered.contains("super-secret-key"));
        assert!(rendered.contains("redacted"));
    }

    mod associated_data {
        use super::*;

        #[test]
        fn matching_context_opens() {
            let codec =
                RequestStateCodec::try_new(b"key-key-key-key-key-key-key-key!!".to_vec()).unwrap();
            let ctx = b"user:alice|tools/call:weather";
            let sealed = codec.seal_with(b"state", &SealOptions::new().associated_data(ctx));
            assert_eq!(codec.open_with(&sealed, ctx).unwrap(), b"state");
        }

        #[test]
        fn different_context_is_rejected() {
            let codec =
                RequestStateCodec::try_new(b"key-key-key-key-key-key-key-key!!".to_vec()).unwrap();
            let sealed =
                codec.seal_with(b"state", &SealOptions::new().associated_data(b"user:alice"));
            assert!(matches!(
                codec.open_with(&sealed, b"user:bob"),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }

        #[test]
        fn missing_context_is_rejected() {
            let codec =
                RequestStateCodec::try_new(b"key-key-key-key-key-key-key-key!!".to_vec()).unwrap();
            let sealed =
                codec.seal_with(b"state", &SealOptions::new().associated_data(b"user:alice"));
            // Opening without the associated data must fail closed.
            assert!(matches!(
                codec.open(&sealed),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }
    }

    mod ttl {
        use super::*;

        const KEY: &[u8] = b"ttl-signing-key-ttl-signing-key!!";

        #[test]
        fn within_ttl_opens() {
            let codec = RequestStateCodec::try_new(KEY.to_vec()).unwrap();
            let sealed = codec.seal_at(
                b"state",
                &SealOptions::new().ttl(Duration::from_secs(60)),
                1_000,
            );
            // 30s later, still valid.
            assert_eq!(codec.open_at(&sealed, &[], 31_000).unwrap(), b"state");
        }

        #[test]
        fn past_ttl_is_expired() {
            let codec = RequestStateCodec::try_new(KEY.to_vec()).unwrap();
            let sealed = codec.seal_at(
                b"state",
                &SealOptions::new().ttl(Duration::from_secs(60)),
                1_000,
            );
            // 61s later, expired.
            assert!(matches!(
                codec.open_at(&sealed, &[], 62_000),
                Err(RequestStateError::Expired)
            ));
        }

        #[test]
        fn no_ttl_never_expires() {
            let codec = RequestStateCodec::try_new(KEY.to_vec()).unwrap();
            let sealed = codec.seal_at(b"state", &SealOptions::new(), 1_000);
            assert_eq!(codec.open_at(&sealed, &[], i64::MAX).unwrap(), b"state");
        }

        #[test]
        fn ttl_and_associated_data_combine() {
            let codec = RequestStateCodec::try_new(KEY.to_vec()).unwrap();
            let ctx = b"user:alice";
            let sealed = codec.seal_at(
                b"state",
                &SealOptions::new()
                    .associated_data(ctx)
                    .ttl(Duration::from_secs(60)),
                1_000,
            );
            assert_eq!(codec.open_at(&sealed, ctx, 10_000).unwrap(), b"state");
            assert!(matches!(
                codec.open_at(&sealed, b"user:bob", 10_000),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
            assert!(matches!(
                codec.open_at(&sealed, ctx, 99_000),
                Err(RequestStateError::Expired)
            ));
        }
    }

    mod key_rotation {
        use super::*;

        const KEY_A: &[u8] = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        const KEY_B: &[u8] = b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        const KEY_C: &[u8] = b"cccccccccccccccccccccccccccccccc";
        const KAT_KEY: &[u8] = b"0123456789abcdef0123456789abcdef";
        const KAT_KID: &str = "rotation-key-2026-08";
        const KAT_AD: &[u8] = b"user:alice|request:weather";
        const KAT_NOW_MS: i64 = 1_700_000_000_000;

        fn two_key_ring(active: &str) -> RequestStateCodec {
            RequestStateCodec::new_with_keyring(active, [("a", KEY_A), ("b", KEY_B)]).unwrap()
        }

        fn body(expiry: i64, payload: &[u8]) -> Vec<u8> {
            let mut body = expiry.to_be_bytes().to_vec();
            body.extend_from_slice(payload);
            body
        }

        fn replace_segment(token: &str, index: usize, replacement: &str) -> String {
            let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
            parts[index] = replacement.to_owned();
            parts.join(".")
        }

        fn test_mac(
            key: &[u8],
            domain: &[u8],
            kid: Option<&[u8]>,
            associated_data: &[u8],
            body: &[u8],
        ) -> Vec<u8> {
            let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
            mac.update(domain);
            if let Some(kid) = kid {
                mac.update(&(kid.len() as u64).to_be_bytes());
                mac.update(kid);
            }
            mac.update(&(associated_data.len() as u64).to_be_bytes());
            mac.update(associated_data);
            mac.update(body);
            mac.finalize().into_bytes().to_vec()
        }

        fn raw_rs1(body: &[u8], tag: &[u8]) -> String {
            format!(
                "rs1.{}.{}",
                URL_SAFE_NO_PAD.encode(body),
                URL_SAFE_NO_PAD.encode(tag)
            )
        }

        fn raw_rs2(kid: &[u8], body: &[u8], tag: &[u8]) -> String {
            format!(
                "rs2.{}.{}.{}",
                URL_SAFE_NO_PAD.encode(kid),
                URL_SAFE_NO_PAD.encode(body),
                URL_SAFE_NO_PAD.encode(tag)
            )
        }

        #[test]
        fn rs1_known_answer_is_unchanged() {
            // Independently checked with Python stdlib HMAC and Ruby OpenSSL.
            let codec = RequestStateCodec::try_new(KAT_KEY).unwrap();
            let sealed = codec.seal_at(
                b"step=2",
                &SealOptions::new()
                    .associated_data(KAT_AD)
                    .ttl(Duration::from_secs(90)),
                KAT_NOW_MS,
            );
            assert_eq!(
                sealed,
                "rs1.AAABi8_mx5BzdGVwPTI.GQgS0X7mtSz8ZOy_kld2Zjuc4gAMGpBL74EghWI36IQ"
            );
        }

        #[test]
        fn rs2_known_answer_matches_wire_specification() {
            // Independently checked with Python stdlib HMAC and Ruby OpenSSL.
            let codec = RequestStateCodec::new_with_keyring(KAT_KID, [(KAT_KID, KAT_KEY)]).unwrap();
            let sealed = codec.seal_at(
                b"step=2",
                &SealOptions::new()
                    .associated_data(KAT_AD)
                    .ttl(Duration::from_secs(90)),
                KAT_NOW_MS,
            );
            assert_eq!(
                sealed,
                "rs2.cm90YXRpb24ta2V5LTIwMjYtMDg.AAABi8_mx5BzdGVwPTI.twv2acu7lKXqebyrmit-JrHHZm-BkKlBQEMMtL3lHk8"
            );
        }

        #[test]
        fn rs2_roundtrips_with_associated_data_and_ttl() {
            let codec = two_key_ring("a");
            let options = SealOptions::new()
                .associated_data(b"user:alice")
                .ttl(Duration::from_secs(60));

            let sealed = codec.seal_at(b"state", &options, 1_000);
            assert!(sealed.starts_with("rs2.YQ."));
            assert_eq!(
                codec.open_at(&sealed, b"user:alice", 30_000).unwrap(),
                b"state"
            );
            assert!(matches!(
                codec.open_at(&sealed, b"user:bob", 30_000),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
            assert!(matches!(
                codec.open_at(&sealed, b"user:alice", 70_000),
                Err(RequestStateError::Expired)
            ));
        }

        #[test]
        fn rotation_keeps_previous_rs2_key_verifiable() {
            let signer_a = two_key_ring("a");
            let token_a = signer_a.seal(b"state-a");

            let signer_b = two_key_ring("b");
            assert_eq!(signer_b.open(&token_a).unwrap(), b"state-a");
            let token_b = signer_b.seal(b"state-b");
            assert!(token_b.starts_with("rs2.Yg."));
            assert_eq!(signer_b.open(&token_b).unwrap(), b"state-b");

            let without_a = RequestStateCodec::new_with_keyring("b", [("b", KEY_B)]).unwrap();
            assert!(matches!(
                without_a.open(&token_a),
                Err(RequestStateError::UnknownKeyId)
            ));
        }

        #[test]
        fn rolling_migration_is_bidirectionally_compatible() {
            let old = RequestStateCodec::try_new(KEY_A).unwrap();
            let transitional =
                RequestStateCodec::new_with_keyring("new", [("old", KEY_A), ("new", KEY_B)])
                    .unwrap()
                    .with_rs1_signing("old")
                    .unwrap();
            let promoted =
                RequestStateCodec::new_with_keyring("new", [("old", KEY_A), ("new", KEY_B)])
                    .unwrap()
                    .with_rs1_fallback("old")
                    .unwrap();
            let retired = RequestStateCodec::new_with_keyring("new", [("new", KEY_B)]).unwrap();

            let old_token = old.seal(b"old");
            assert_eq!(transitional.open(&old_token).unwrap(), b"old");

            let transitional_token = transitional.seal(b"transition");
            assert!(transitional_token.starts_with("rs1."));
            assert_eq!(old.open(&transitional_token).unwrap(), b"transition");
            assert_eq!(promoted.open(&transitional_token).unwrap(), b"transition");

            let promoted_token = promoted.seal(b"promoted");
            assert!(promoted_token.starts_with("rs2."));
            assert_eq!(transitional.open(&promoted_token).unwrap(), b"promoted");
            assert_eq!(retired.open(&promoted_token).unwrap(), b"promoted");
            assert!(matches!(
                retired.open(&old_token),
                Err(RequestStateError::UnknownKeyId)
            ));
        }

        #[test]
        fn multiple_legacy_fallbacks_are_supported() {
            let legacy_a = RequestStateCodec::try_new(KEY_A).unwrap().seal(b"a");
            let legacy_b = RequestStateCodec::try_new(KEY_B).unwrap().seal(b"b");
            let legacy_c = RequestStateCodec::try_new(KEY_C).unwrap().seal(b"c");
            let ring = RequestStateCodec::new_with_keyring(
                "new",
                [("a", KEY_A), ("b", KEY_B), ("new", KEY_C)],
            )
            .unwrap()
            .with_rs1_fallback("a")
            .unwrap()
            .with_rs1_fallback("b")
            .unwrap();

            assert_eq!(ring.open(&legacy_a).unwrap(), b"a");
            assert_eq!(ring.open(&legacy_b).unwrap(), b"b");
            assert!(matches!(
                ring.open(&legacy_c),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }

        #[test]
        fn kid_is_authenticated_even_when_ids_share_key_bytes() {
            let codec =
                RequestStateCodec::new_with_keyring("a", [("a", KEY_A), ("b", KEY_A)]).unwrap();
            let sealed = codec.seal(b"state");
            let swapped = replace_segment(&sealed, 1, &URL_SAFE_NO_PAD.encode(b"b"));
            assert!(matches!(
                codec.open(&swapped),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }

        #[test]
        fn independent_rs2_segment_tampering_is_rejected() {
            let codec = two_key_ring("a");
            let sealed = codec.seal(b"state");

            let swapped_kid = replace_segment(&sealed, 1, &URL_SAFE_NO_PAD.encode(b"b"));
            let tampered_body = replace_segment(&sealed, 2, &URL_SAFE_NO_PAD.encode(b"changed"));
            let tampered_tag = replace_segment(&sealed, 3, &URL_SAFE_NO_PAD.encode([0_u8; 32]));

            for tampered in [swapped_kid, tampered_body, tampered_tag] {
                assert!(matches!(
                    codec.open(&tampered),
                    Err(RequestStateError::IntegrityCheckFailed)
                ));
            }
        }

        #[test]
        fn version_domains_are_cryptographically_separate() {
            let token_body = body(0, b"state");

            let wrong_v2_tag = test_mac(KEY_A, DOMAIN_V1, Some(b"a"), b"", &token_body);
            let wrong_v2 = raw_rs2(b"a", &token_body, &wrong_v2_tag);
            assert!(matches!(
                two_key_ring("a").open(&wrong_v2),
                Err(RequestStateError::IntegrityCheckFailed)
            ));

            let wrong_v1_tag = test_mac(KEY_A, DOMAIN_V2, None, b"", &token_body);
            let wrong_v1 = raw_rs1(&token_body, &wrong_v1_tag);
            assert!(matches!(
                RequestStateCodec::try_new(KEY_A).unwrap().open(&wrong_v1),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }

        #[test]
        fn constructor_invariants_are_enforced() {
            let empty =
                RequestStateCodec::new_with_keyring("a", std::iter::empty::<(&str, &[u8])>());
            assert!(matches!(empty, Err(RequestStateError::InvalidKeyring(_))));

            let duplicate = RequestStateCodec::new_with_keyring("a", [("a", KEY_A), ("a", KEY_B)]);
            assert!(matches!(
                duplicate,
                Err(RequestStateError::InvalidKeyring(_))
            ));

            let empty_kid = RequestStateCodec::new_with_keyring("", [("", KEY_A)]);
            assert!(matches!(
                empty_kid,
                Err(RequestStateError::InvalidKeyring(_))
            ));

            let oversized = "x".repeat(MAX_KID_LEN + 1);
            let oversized_kid =
                RequestStateCodec::new_with_keyring(oversized.clone(), [(oversized, KEY_A)]);
            assert!(matches!(
                oversized_kid,
                Err(RequestStateError::InvalidKeyring(_))
            ));

            let absent_active = RequestStateCodec::new_with_keyring("missing", [("a", KEY_A)]);
            assert!(matches!(
                absent_active,
                Err(RequestStateError::InvalidKeyring(_))
            ));

            let short_key = RequestStateCodec::new_with_keyring(
                "a",
                [("a", vec![0; RequestStateCodec::MIN_KEY_LENGTH - 1])],
            );
            assert!(matches!(
                short_key,
                Err(RequestStateError::KeyTooShort { .. })
            ));

            assert!(matches!(
                RequestStateCodec::try_new(KEY_A)
                    .unwrap()
                    .with_rs1_signing("a"),
                Err(RequestStateError::InvalidKeyring(_))
            ));
            assert!(matches!(
                two_key_ring("a").with_rs1_signing("missing"),
                Err(RequestStateError::InvalidKeyring(_))
            ));
            assert!(matches!(
                RequestStateCodec::try_new(KEY_A)
                    .unwrap()
                    .with_rs1_fallback("a"),
                Err(RequestStateError::InvalidKeyring(_))
            ));
            assert!(matches!(
                two_key_ring("a").with_rs1_fallback("missing"),
                Err(RequestStateError::InvalidKeyring(_))
            ));
        }

        #[test]
        fn maximum_length_kid_roundtrips_and_oversized_wire_kid_is_rejected() {
            let max_kid = "x".repeat(MAX_KID_LEN);
            let codec =
                RequestStateCodec::new_with_keyring(max_kid.clone(), [(max_kid, KEY_A)]).unwrap();
            let token = codec.seal(b"state");
            assert_eq!(codec.open(&token).unwrap(), b"state");

            let encoded_oversized = URL_SAFE_NO_PAD.encode("x".repeat(MAX_KID_LEN + 1));
            assert!(encoded_oversized.len() > MAX_ENCODED_KID_LEN);
            let oversized = format!("rs2.{encoded_oversized}.!!!!.!!!!");
            assert!(matches!(
                codec.open(&oversized),
                Err(RequestStateError::InvalidKeyId)
            ));

            let overlong_invalid_base64 =
                format!("rs2.{}.!!!!.!!!!", "!".repeat(MAX_ENCODED_KID_LEN + 1));
            assert!(matches!(
                codec.open(&overlong_invalid_base64),
                Err(RequestStateError::InvalidKeyId)
            ));
        }

        #[test]
        fn parser_rejects_invalid_tokens_and_unavailable_keys() {
            let codec = two_key_ring("a");
            for malformed in [
                "rs2",
                "rs2.YQ",
                "rs2.YQ.body",
                "rs2.YQ.body.tag.extra",
                "rs3.YQ.body.tag",
            ] {
                assert!(matches!(
                    codec.open(malformed),
                    Err(RequestStateError::MalformedFormat)
                ));
            }

            let valid_rs2 = codec.seal(b"state");
            assert!(matches!(
                codec.open(&replace_segment(&valid_rs2, 1, "!!!!")),
                Err(RequestStateError::InvalidEncoding)
            ));
            assert!(matches!(
                codec.open(&replace_segment(&valid_rs2, 1, "")),
                Err(RequestStateError::InvalidKeyId)
            ));
            let non_utf8 = URL_SAFE_NO_PAD.encode([0xff]);
            assert!(matches!(
                codec.open(&replace_segment(&valid_rs2, 1, &non_utf8)),
                Err(RequestStateError::InvalidKeyId)
            ));

            assert!(matches!(
                RequestStateCodec::try_new(KEY_A).unwrap().open(&valid_rs2),
                Err(RequestStateError::UnknownKeyId)
            ));

            let valid_rs1 = RequestStateCodec::try_new(KEY_A).unwrap().seal(b"state");
            assert!(matches!(
                codec.open(&valid_rs1),
                Err(RequestStateError::UnknownKeyId)
            ));
        }

        #[test]
        fn authenticated_short_body_is_malformed() {
            let short_body = b"short";
            let tag = RequestStateCodec::mac_v2(KEY_A, b"a", b"", short_body)
                .finalize()
                .into_bytes();
            let token = raw_rs2(b"a", short_body, tag.as_slice());
            assert!(matches!(
                two_key_ring("a").open(&token),
                Err(RequestStateError::MalformedFormat)
            ));
        }

        #[test]
        fn serde_is_reached_only_after_integrity_verification() {
            let codec = two_key_ring("a");
            let invalid_json = codec.seal(b"{not-json");
            let opened: Result<serde_json::Value, _> = codec.open_json(&invalid_json);
            assert!(matches!(opened, Err(RequestStateError::Deserialization(_))));

            let valid_json = codec.seal(b"{}");
            let tampered_body = body(0, b"{not-json");
            let tampered = replace_segment(&valid_json, 2, &URL_SAFE_NO_PAD.encode(tampered_body));
            let opened: Result<serde_json::Value, _> = codec.open_json(&tampered);
            assert!(matches!(
                opened,
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }

        #[test]
        fn ring_debug_redacts_all_key_material() {
            let codec = two_key_ring("b").with_rs1_fallback("a").unwrap();
            let rendered = format!("{codec:?}");
            assert!(!rendered.contains(std::str::from_utf8(KEY_A).unwrap()));
            assert!(!rendered.contains(std::str::from_utf8(KEY_B).unwrap()));
            assert!(rendered.contains("redacted"));
        }

        #[test]
        fn mutated_tokens_do_not_panic() {
            let codec = two_key_ring("a").with_rs1_fallback("a").unwrap();
            let valid = [
                RequestStateCodec::try_new(KEY_A).unwrap().seal(b"state"),
                codec.seal(b"state"),
            ];
            let mut corpus = vec![
                String::new(),
                ".".to_owned(),
                "...".to_owned(),
                "rs1".to_owned(),
                "rs2".to_owned(),
                "💥".to_owned(),
                "rs2.💥...".to_owned(),
            ];

            for token in valid {
                for end in 0..=token.len() {
                    corpus.push(token[..end].to_owned());
                }
                for index in 0..token.len() {
                    let mut bytes = token.as_bytes().to_vec();
                    bytes[index] = b'!';
                    corpus.push(String::from_utf8(bytes).expect("token is ASCII"));
                }
            }

            for candidate in corpus {
                let _ = codec.open(&candidate);
                let _ = codec.open_with(&candidate, b"context");
            }
        }

        #[test]
        fn prepared_hmac_matches_hmac_crate_across_key_and_payload_lengths() {
            let mut lens: Vec<usize> = (0..=66).collect();
            lens.extend_from_slice(&[127, 128, 129, 512]);

            for key_len in [1usize, 32, 63, 64, 65, 128] {
                let key: Vec<u8> = (0..key_len)
                    .map(|i| (i as u8).wrapping_mul(37).wrapping_add(5))
                    .collect();
                let codec_v1 = RequestStateCodec::new_unchecked(key.clone());
                for ad_len in [0usize, 1, 23, 64, 100] {
                    let ad: Vec<u8> = (0..ad_len).map(|i| b'a' + (i % 26) as u8).collect();
                    for &payload_len in &lens {
                        let payload: Vec<u8> = (0..payload_len)
                            .map(|i| (i as u8).wrapping_mul(13))
                            .collect();
                        let expiry: i64 = if payload_len % 2 == 0 {
                            0
                        } else {
                            1_700_000_000_000
                        };
                        let mut opts = SealOptions::new().associated_data(&ad);
                        if expiry != 0 {
                            opts = opts.ttl(Duration::from_millis(expiry as u64));
                        }
                        let sealed = codec_v1.seal_at(&payload, &opts, 0);
                        let mut full_body = expiry.to_be_bytes().to_vec();
                        full_body.extend_from_slice(&payload);
                        let expected_tag = RequestStateCodec::mac_v1(&key, &ad, &full_body)
                            .finalize()
                            .into_bytes();
                        let expected = raw_rs1(&full_body, expected_tag.as_slice());
                        assert_eq!(
                            sealed, expected,
                            "rs1 mismatch for key_len={key_len} ad_len={ad_len} payload_len={payload_len}"
                        );
                        let opened = codec_v1
                            .open_at(&sealed, &ad, expiry)
                            .expect("rs1 open must succeed");
                        assert_eq!(opened, payload);
                        assert_eq!(opened.capacity(), payload.len());
                    }
                }

                if key_len >= RequestStateCodec::MIN_KEY_LENGTH {
                    for kid_len in [1usize, 10, 31, 32, 64, 255] {
                        let kid: String = (0..kid_len)
                            .map(|i| char::from(b'a' + (i % 26) as u8))
                            .collect();
                        let signer = RequestStateCodec::new_with_keyring(
                            kid.as_str(),
                            [("active-other", KEY_B), (kid.as_str(), key.as_slice())],
                        )
                        .unwrap();
                        let verifier = RequestStateCodec::new_with_keyring(
                            "active-other",
                            [("active-other", KEY_B), (kid.as_str(), key.as_slice())],
                        )
                        .unwrap();
                        let ad = b"user:alice|tools/call:weather";
                        for &payload_len in
                            &[0usize, 1, 2, 3, 4, 7, 8, 9, 12, 55, 56, 63, 64, 65, 256]
                        {
                            let payload: Vec<u8> =
                                (0..payload_len).map(|i| (i as u8) ^ 0x5a).collect();
                            let expiry: i64 = 1_700_000_000_000;
                            let opts = SealOptions::new()
                                .associated_data(ad)
                                .ttl(Duration::from_millis(expiry as u64));
                            let sealed = signer.seal_at(&payload, &opts, 0);
                            let mut full_body = expiry.to_be_bytes().to_vec();
                            full_body.extend_from_slice(&payload);
                            let expected_tag =
                                RequestStateCodec::mac_v2(&key, kid.as_bytes(), ad, &full_body)
                                    .finalize()
                                    .into_bytes();
                            let expected =
                                raw_rs2(kid.as_bytes(), &full_body, expected_tag.as_slice());
                            assert_eq!(
                                sealed, expected,
                                "rs2 mismatch for key_len={key_len} kid_len={kid_len} payload_len={payload_len}"
                            );
                            let opened = signer
                                .open_at(&sealed, ad, expiry)
                                .expect("rs2 active open must succeed");
                            assert_eq!(opened, payload);
                            assert_eq!(opened.capacity(), payload.len());
                            let opened_rotated = verifier
                                .open_at(&sealed, ad, expiry)
                                .expect("rs2 rotated open must succeed");
                            assert_eq!(opened_rotated, payload);
                            assert_eq!(opened_rotated.capacity(), payload.len());
                        }
                    }
                }
            }
        }

        #[test]
        fn non_canonical_base64_and_tag_error_precedence() {
            let codec = two_key_ring("a");
            let token = codec.seal(b"hello");
            let parts: Vec<&str> = token.split('.').collect();
            assert_eq!(parts.len(), 4);

            // Non-canonical trailing bits in tag: 43-char tag encodes 32 bytes (258 bits -> 2 trailing zero bits).
            let tag_bytes = URL_SAFE_NO_PAD.decode(parts[3]).unwrap();
            let mut tag_chars: Vec<u8> = parts[3].as_bytes().to_vec();
            let last = tag_chars.len() - 1;
            let alpha = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let pos = alpha.iter().position(|&c| c == tag_chars[last]).unwrap();
            tag_chars[last] = alpha[pos ^ 1];
            let non_canonical_tag = std::str::from_utf8(&tag_chars).unwrap();
            assert!(URL_SAFE_NO_PAD.decode(non_canonical_tag).is_err());
            let bad_tag_token = replace_segment(&token, 3, non_canonical_tag);
            assert!(matches!(
                codec.open(&bad_tag_token),
                Err(RequestStateError::InvalidEncoding)
            ));

            // Oversized invalid base64 tag must still report InvalidEncoding.
            let oversized_invalid_tag = format!("{}!", parts[3]);
            let bad_enc_token = replace_segment(&token, 3, &oversized_invalid_tag);
            assert!(matches!(
                codec.open(&bad_enc_token),
                Err(RequestStateError::InvalidEncoding)
            ));

            // Oversized valid base64 tag must report IntegrityCheckFailed.
            let mut oversized_bytes = tag_bytes;
            oversized_bytes.push(0);
            let oversized_valid_tag = URL_SAFE_NO_PAD.encode(oversized_bytes);
            let bad_len_token = replace_segment(&token, 3, &oversized_valid_tag);
            assert!(matches!(
                codec.open(&bad_len_token),
                Err(RequestStateError::IntegrityCheckFailed)
            ));
        }
    }
}
