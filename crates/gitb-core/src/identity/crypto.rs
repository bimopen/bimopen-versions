// SPDX-FileCopyrightText: 2026 Antonio Sanna <atsanna@antoniosanna.dev>
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Portable Ed25519 providers and strict public encodings.
//!
//! A signature proves control of a key, not a person's physical presence. The
//! memory provider is intentionally not a protected operating-system key store.
//! Callers generate seeds using their platform's qualified randomness provider;
//! neither this module nor the session wrapper generates or persists secrets.

use crate::CredentialId;
use ed25519_dalek::{Signer as DalekSigner, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fmt, str::FromStr, time::Duration};
use thiserror::Error;

/// Public failure categories never include seed material or provider internals.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("public key encoding is not canonical")]
    NonCanonicalPublicKey,
    #[error("public key is invalid")]
    InvalidPublicKey,
    #[error("weak public keys are not accepted")]
    WeakPublicKey,
    #[error("signature verification failed")]
    InvalidSignature,
    #[error("encoding requires fixed-length lowercase hexadecimal")]
    InvalidHexEncoding,
    #[error("signing session is locked")]
    Locked,
    #[error("signing session expired")]
    Expired,
    #[error("monotonic clock moved backward; signing session was locked")]
    BackwardClock,
    #[error("idle timeout must be positive")]
    InvalidIdleTimeout,
    #[error("signing provider failed")]
    ProviderFailure,
}

/// A canonical, non-weak Ed25519 verification key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey([u8; 32]);

impl PublicKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self, CryptoError> {
        // Compressed Edwards-y stores the sign of x in the high bit. Dalek
        // permits some noncanonical encodings; reject y >= 2^255 - 19 here so
        // a key has a single public serialization and credential identifier.
        let mut y = bytes;
        y[31] &= 0x7f;
        let mut modulus = [0xff; 32];
        modulus[0] = 0xed;
        modulus[31] = 0x7f;
        if y.iter().rev().cmp(modulus.iter().rev()) != std::cmp::Ordering::Less {
            return Err(CryptoError::NonCanonicalPublicKey);
        }
        let key = VerifyingKey::from_bytes(&bytes).map_err(|_| CryptoError::InvalidPublicKey)?;
        if key.is_weak() {
            return Err(CryptoError::WeakPublicKey);
        }
        // The only sign ambiguity for an Edwards point is x == 0; those
        // points have small order and were rejected by the weak-key check.
        Ok(Self(bytes))
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn credential_id(&self) -> CredentialId {
        let mut hash = Sha256::new();
        hash.update(b"gitb/ed25519-public-key/v1\0");
        hash.update(self.0);
        CredentialId::from_bytes(hash.finalize().into())
    }

    pub fn verify(&self, message: &[u8], signature: &Signature) -> Result<(), CryptoError> {
        let key = VerifyingKey::from_bytes(&self.0).map_err(|_| CryptoError::InvalidPublicKey)?;
        key.verify_strict(message, &ed25519_dalek::Signature::from_bytes(&signature.0))
            .map_err(|_| CryptoError::InvalidSignature)
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PublicKey")
            .field(&hex::encode(self.0))
            .finish()
    }
}

/// Raw signatures are accepted for transport; validity is checked against the
/// exact message and public key by [`PublicKey::verify`].
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Signature([u8; 64]);

impl Signature {
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Signature")
            .field(&hex::encode(self.0))
            .finish()
    }
}

fn decode_hex<const N: usize>(text: &str) -> Result<[u8; N], CryptoError> {
    if text.len() != N * 2
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(CryptoError::InvalidHexEncoding);
    }
    let mut bytes = [0; N];
    hex::decode_to_slice(text, &mut bytes).map_err(|_| CryptoError::InvalidHexEncoding)?;
    Ok(bytes)
}

macro_rules! public_hex {
    ($name:ident, $size:expr) => {
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(self.0))
            }
        }
        impl FromStr for $name {
            type Err = CryptoError;
            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Self::from_bytes(decode_hex::<$size>(text)?)
            }
        }
        impl TryFrom<String> for $name {
            type Error = CryptoError;
            fn try_from(text: String) -> Result<Self, Self::Error> {
                text.parse()
            }
        }
        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.to_string()
            }
        }
    };
}
public_hex!(PublicKey, 32);

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}
impl FromStr for Signature {
    type Err = CryptoError;
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self::from_bytes(decode_hex(text)?))
    }
}
impl TryFrom<String> for Signature {
    type Error = CryptoError;
    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}
impl From<Signature> for String {
    fn from(value: Signature) -> Self {
        value.to_string()
    }
}

/// Provider boundary for in-memory, operating-system, or external signers.
/// An implementation must not turn a locked or failed request into a signature.
pub trait Signer {
    fn public_key(&self) -> PublicKey;
    fn sign(&mut self, message: &[u8]) -> Result<Signature, CryptoError>;
}

/// In-memory signing only. The underlying key zeroizes its owned secret on
/// drop; this does not protect caller-owned seed copies, swap, or process dumps.
pub struct MemorySigner(SigningKey);

impl MemorySigner {
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&seed))
    }
    /// Borrow a caller-owned seed, allowing its zeroizing owner to retain
    /// responsibility for wiping the input without an extra owned parameter.
    pub fn from_seed_ref(seed: &[u8; 32]) -> Self {
        Self(SigningKey::from_bytes(seed))
    }
}

impl fmt::Debug for MemorySigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemorySigner([REDACTED])")
    }
}

impl Signer for MemorySigner {
    fn public_key(&self) -> PublicKey {
        // Standard basepoint multiplication produces a canonical non-weak key.
        PublicKey(self.0.verifying_key().to_bytes())
    }

    fn sign(&mut self, message: &[u8]) -> Result<Signature, CryptoError> {
        Ok(Signature(self.0.sign(message).to_bytes()))
    }
}

/// A disposable unlocked provider with caller-supplied monotonic timestamps.
///
/// The host must call `expire_at` when enforcing an idle deadline without a
/// signing attempt. There is no background timer or assumption about native
/// clocks. Signing is always checked, including at the exact expiry boundary.
/// Dropping the provider revokes this wrapper's access, not other key copies.
pub struct SigningSession<S: Signer> {
    signer: Option<S>,
    public_key: PublicKey,
    idle_timeout: Duration,
    last_activity: Duration,
    last_observed: Duration,
}

impl<S: Signer> fmt::Debug for SigningSession<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SigningSession")
            .field("public_key", &self.public_key)
            .field("locked", &self.is_locked())
            .finish_non_exhaustive()
    }
}

impl<S: Signer> SigningSession<S> {
    pub fn new(signer: S, now: Duration, idle_timeout: Duration) -> Result<Self, CryptoError> {
        if idle_timeout.is_zero() {
            return Err(CryptoError::InvalidIdleTimeout);
        }
        Ok(Self {
            public_key: signer.public_key(),
            signer: Some(signer),
            idle_timeout,
            last_activity: now,
            last_observed: now,
        })
    }

    pub const fn public_key(&self) -> PublicKey {
        self.public_key
    }

    pub const fn is_locked(&self) -> bool {
        self.signer.is_none()
    }

    pub fn lock(&mut self) {
        self.signer = None;
    }

    pub fn expire_at(&mut self, now: Duration) -> Result<(), CryptoError> {
        if self.is_locked() {
            return Err(CryptoError::Locked);
        }
        if now < self.last_observed {
            self.lock();
            return Err(CryptoError::BackwardClock);
        }
        self.last_observed = now;
        if now.saturating_sub(self.last_activity) >= self.idle_timeout {
            self.lock();
            return Err(CryptoError::Expired);
        }
        Ok(())
    }

    pub fn sign_at(&mut self, now: Duration, message: &[u8]) -> Result<Signature, CryptoError> {
        self.expire_at(now)?;
        let signer = self.signer.as_mut().ok_or(CryptoError::Locked)?;
        let signature = signer.sign(message)?;
        // A provider can be external; do not return an invalid or mismatched
        // signature as a successful authenticated operation.
        self.public_key.verify(message, &signature)?;
        self.last_activity = now;
        Ok(signature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    fn bytes<const N: usize>(text: &str) -> [u8; N] {
        decode_hex(text).unwrap()
    }

    #[test]
    fn rfc8032_empty_message_known_answer() {
        let mut signer = MemorySigner::from_seed(bytes(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        ));
        assert_eq!(
            signer.public_key().to_string(),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        let expected: Signature = concat!(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555f",
            "b8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        )
        .parse()
        .unwrap();
        assert_eq!(signer.sign(b"").unwrap(), expected);
        signer.public_key().verify(b"", &expected).unwrap();
        assert_eq!(
            signer.public_key().credential_id().to_string(),
            "4b7e81f49975f7ea70d477b44517f3cd3b4d7f9e8b3fb1bafd1fd5a7f6fd1ded"
        );
    }

    #[test]
    fn rfc8032_one_byte_known_answer() {
        let mut signer = MemorySigner::from_seed(bytes(
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        ));
        assert_eq!(
            signer.public_key().to_string(),
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c"
        );
        let expected: Signature = concat!(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da",
            "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
        )
        .parse()
        .unwrap();
        assert_eq!(signer.sign(&[0x72]).unwrap(), expected);
        signer.public_key().verify(&[0x72], &expected).unwrap();
    }

    #[test]
    fn wrong_message_key_and_malleated_signature_are_rejected() {
        let mut signer = MemorySigner::from_seed([1; 32]);
        let signature = signer.sign(b"approved candidate").unwrap();
        assert_eq!(
            signer.public_key().verify(b"other candidate", &signature),
            Err(CryptoError::InvalidSignature)
        );
        assert_eq!(
            MemorySigner::from_seed([2; 32])
                .public_key()
                .verify(b"approved candidate", &signature),
            Err(CryptoError::InvalidSignature)
        );
        let mut corrupt = *signature.as_bytes();
        corrupt[63] |= 0x80;
        assert_eq!(
            signer
                .public_key()
                .verify(b"approved candidate", &Signature::from_bytes(corrupt)),
            Err(CryptoError::InvalidSignature)
        );
        // Adding the group order L leaves the group equation unchanged but
        // creates a noncanonical scalar. Strict verification must reject it.
        let order: [u8; 32] =
            bytes("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010");
        let mut malleated = *signature.as_bytes();
        let mut carry = 0u16;
        for (scalar, increment) in malleated[32..].iter_mut().zip(order) {
            let sum = u16::from(*scalar) + u16::from(increment) + carry;
            *scalar = sum as u8;
            carry = sum >> 8;
        }
        assert_eq!(
            signer
                .public_key()
                .verify(b"approved candidate", &Signature::from_bytes(malleated)),
            Err(CryptoError::InvalidSignature)
        );
        let mut identity_r = *signature.as_bytes();
        identity_r[..32].fill(0);
        identity_r[0] = 1;
        assert!(
            signer
                .public_key()
                .verify(b"approved candidate", &Signature::from_bytes(identity_r))
                .is_err()
        );
    }

    #[test]
    fn public_keys_reject_noncanonical_weak_and_invalid_points() {
        let mut modulus = [0xff; 32];
        modulus[0] = 0xed;
        modulus[31] = 0x7f;
        assert_eq!(
            PublicKey::from_bytes(modulus),
            Err(CryptoError::NonCanonicalPublicKey)
        );
        assert_eq!(
            PublicKey::from_bytes([0xff; 32]),
            Err(CryptoError::NonCanonicalPublicKey)
        );
        for mut weak in [[0; 32], {
            let mut p = [0; 32];
            p[0] = 1;
            p
        }] {
            assert_eq!(PublicKey::from_bytes(weak), Err(CryptoError::WeakPublicKey));
            weak[31] |= 0x80;
            assert_eq!(PublicKey::from_bytes(weak), Err(CryptoError::WeakPublicKey));
        }
        // y = 2 does not decompress to a point on the curve.
        let mut invalid = [0; 32];
        invalid[0] = 2;
        assert_eq!(
            PublicKey::from_bytes(invalid),
            Err(CryptoError::InvalidPublicKey)
        );
    }

    #[test]
    fn public_hex_roundtrip_and_strict_deserialization() {
        let mut signer = MemorySigner::from_seed([3; 32]);
        let key = signer.public_key();
        let signature = signer.sign(b"canonical bytes").unwrap();
        assert_eq!(
            serde_json::from_str::<PublicKey>(&serde_json::to_string(&key).unwrap()).unwrap(),
            key
        );
        assert_eq!(
            serde_json::from_str::<Signature>(&serde_json::to_string(&signature).unwrap()).unwrap(),
            signature
        );
        for invalid in [
            key.to_string().to_uppercase(),
            format!(" {}", key),
            "00".into(),
            "g".repeat(64),
        ] {
            assert!(invalid.parse::<PublicKey>().is_err());
            assert!(serde_json::from_str::<PublicKey>(&format!("\"{invalid}\"")).is_err());
        }
        for invalid in [
            signature.to_string().to_uppercase(),
            "00".into(),
            "g".repeat(128),
        ] {
            assert!(invalid.parse::<Signature>().is_err());
        }
        assert!(
            serde_json::from_str::<PublicKey>(&format!("[{}]", "0,".repeat(31) + "0")).is_err()
        );
        assert!(serde_json::from_str::<PublicKey>(&format!("\"{}\"", "00".repeat(32))).is_err());
        assert!(serde_json::from_str::<Signature>("null").is_err());
    }

    #[test]
    fn credential_identifier_is_domain_separated_and_stable() {
        let key = MemorySigner::from_seed([4; 32]).public_key();
        let mut preimage = b"gitb/ed25519-public-key/v1\0".to_vec();
        preimage.extend_from_slice(key.as_bytes());
        assert_eq!(
            key.credential_id().as_bytes(),
            &<[u8; 32]>::from(Sha256::digest(preimage))
        );
        assert_ne!(
            key.credential_id().as_bytes(),
            &<[u8; 32]>::from(Sha256::digest(key.as_bytes()))
        );
        assert_ne!(
            key.credential_id(),
            MemorySigner::from_seed([5; 32])
                .public_key()
                .credential_id()
        );
    }

    #[test]
    fn secret_debug_is_redacted() {
        let signer = MemorySigner::from_seed([0xab; 32]);
        assert_eq!(format!("{signer:?}"), "MemorySigner([REDACTED])");
        assert!(!format!("{signer:?}").contains(&"ab".repeat(32)));
    }

    struct DropSigner {
        inner: MemorySigner,
        dropped: Arc<AtomicBool>,
    }
    impl Signer for DropSigner {
        fn public_key(&self) -> PublicKey {
            self.inner.public_key()
        }
        fn sign(&mut self, message: &[u8]) -> Result<Signature, CryptoError> {
            self.inner.sign(message)
        }
    }
    impl Drop for DropSigner {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }
    fn session() -> (SigningSession<DropSigner>, Arc<AtomicBool>) {
        let dropped = Arc::new(AtomicBool::new(false));
        let signer = DropSigner {
            inner: MemorySigner::from_seed([6; 32]),
            dropped: dropped.clone(),
        };
        (
            SigningSession::new(signer, Duration::from_secs(10), Duration::from_secs(5)).unwrap(),
            dropped,
        )
    }

    #[test]
    fn sessions_drop_provider_on_lock_and_reject_further_signing() {
        let (mut session, dropped) = session();
        let public_key = session.public_key();
        session.lock();
        assert!(dropped.load(Ordering::SeqCst));
        assert!(session.is_locked());
        assert_eq!(session.public_key(), public_key);
        assert_eq!(
            session.sign_at(Duration::from_secs(11), b"x"),
            Err(CryptoError::Locked)
        );
    }

    #[test]
    fn successful_signing_refreshes_idle_deadline_and_exact_boundary_expires() {
        let (mut session, dropped) = session();
        session.sign_at(Duration::from_secs(14), b"first").unwrap();
        session.expire_at(Duration::from_secs(18)).unwrap();
        assert_eq!(
            session.sign_at(Duration::from_secs(19), b"expired"),
            Err(CryptoError::Expired)
        );
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(
            session.expire_at(Duration::from_secs(20)),
            Err(CryptoError::Locked)
        );
    }

    #[test]
    fn clock_rollback_locks_provider_even_before_last_activity() {
        let (mut session, dropped) = session();
        session.expire_at(Duration::from_secs(12)).unwrap();
        assert_eq!(
            session.sign_at(Duration::from_secs(11), b"rollback"),
            Err(CryptoError::BackwardClock)
        );
        assert!(dropped.load(Ordering::SeqCst));
        assert!(session.is_locked());
    }

    #[test]
    fn invalid_timeout_and_maximum_clock_are_bounded() {
        assert!(matches!(
            SigningSession::new(
                MemorySigner::from_seed([0; 32]),
                Duration::ZERO,
                Duration::ZERO
            ),
            Err(CryptoError::InvalidIdleTimeout)
        ));
        let mut session = SigningSession::new(
            MemorySigner::from_seed([7; 32]),
            Duration::MAX,
            Duration::from_secs(1),
        )
        .unwrap();
        session
            .sign_at(Duration::MAX, b"no arithmetic overflow")
            .unwrap();
        assert_eq!(
            session.expire_at(Duration::ZERO),
            Err(CryptoError::BackwardClock)
        );
    }

    struct BadProvider(MemorySigner);
    impl Signer for BadProvider {
        fn public_key(&self) -> PublicKey {
            self.0.public_key()
        }
        fn sign(&mut self, _message: &[u8]) -> Result<Signature, CryptoError> {
            Ok(Signature::from_bytes([0; 64]))
        }
    }
    #[test]
    fn provider_output_is_verified_and_failure_does_not_refresh_idle_time() {
        let mut session = SigningSession::new(
            BadProvider(MemorySigner::from_seed([8; 32])),
            Duration::ZERO,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(
            session.sign_at(Duration::from_secs(1), b"x"),
            Err(CryptoError::InvalidSignature)
        );
        assert_eq!(
            session.sign_at(Duration::from_secs(2), b"x"),
            Err(CryptoError::Expired)
        );
    }
}
