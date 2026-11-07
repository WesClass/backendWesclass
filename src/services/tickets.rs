use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

pub const QR_ALGORITHM: &str = "Ed25519";
pub const MIN_TTL_SECS: i64 = 30;
pub const MAX_TTL_SECS: i64 = 300;
pub const CLOCK_SKEW_SECS: i64 = 60;
pub const TOKEN_VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QrPayload {
    /// Token format version.
    pub v: u8,
    /// Ticket id.
    pub tid: Uuid,
    /// Event id.
    pub eid: Uuid,
    /// Issued-at (unix seconds).
    pub iat: i64,
    /// Expiry (unix seconds).
    pub exp: i64,
    /// Unique token id, useful for audit/replay analysis.
    pub jti: Uuid,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum QrVerifyError {
    #[error("malformed ticket token")]
    Malformed,
    #[error("invalid ticket signature")]
    BadSignature,
    #[error("ticket token has expired")]
    Expired,
    #[error("ticket token is not valid yet")]
    NotYetValid,
    #[error("unsupported ticket token version")]
    UnsupportedVersion,
}

/// Ed25519 ticket signer.
///
/// Only the public half is sent to gate devices. The private seed is configured through
/// `TICKET_SIGNING_KEY` (base64url, standard base64, or hex) or deterministically derived
/// from `JWT_SECRET` for local development.
#[derive(Clone)]
pub struct TicketSigner {
    signing_key: SigningKey,
    verifying_key: VerifyingKey,
    key_id: String,
    default_ttl_secs: i64,
}

impl TicketSigner {
    pub fn new(seed: [u8; 32], default_ttl_secs: i64) -> Self {
        let signing_key = SigningKey::from_bytes(&seed);
        let verifying_key = signing_key.verifying_key();
        let digest = Sha256::digest(verifying_key.as_bytes());
        let key_id = hex::encode(&digest[..8]);

        Self {
            signing_key,
            verifying_key,
            key_id,
            default_ttl_secs: default_ttl_secs.clamp(MIN_TTL_SECS, MAX_TTL_SECS),
        }
    }

    pub fn from_config(
        encoded_key: Option<&str>,
        jwt_secret: &str,
        default_ttl_secs: i64,
    ) -> Result<Self> {
        let seed = match encoded_key {
            Some(encoded) => decode_seed(encoded)?,
            None => {
                tracing::warn!(
                    "TICKET_SIGNING_KEY is not set; deriving a ticket signing key from JWT_SECRET"
                );
                let mut hasher = Sha256::new();
                hasher.update(b"wesclass-ticket-signer:");
                hasher.update(jwt_secret.as_bytes());
                let digest = hasher.finalize();
                let mut seed = [0_u8; 32];
                seed.copy_from_slice(&digest);
                seed
            }
        };
        Ok(Self::new(seed, default_ttl_secs))
    }

    pub fn generate_for_tests(default_ttl_secs: i64) -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        Self::new(signing_key.to_bytes(), default_ttl_secs)
    }

    /// Returns `(token, expires_at)`.
    pub fn issue(
        &self,
        ticket_id: Uuid,
        event_id: Uuid,
        ttl_secs: Option<i64>,
    ) -> (String, DateTime<Utc>) {
        let now = Utc::now();
        let ttl = ttl_secs
            .unwrap_or(self.default_ttl_secs)
            .clamp(MIN_TTL_SECS, MAX_TTL_SECS);
        let expires_at = now + chrono::Duration::seconds(ttl);
        let payload = QrPayload {
            v: TOKEN_VERSION,
            tid: ticket_id,
            eid: event_id,
            iat: now.timestamp(),
            exp: expires_at.timestamp(),
            jti: Uuid::new_v4(),
        };
        let payload_bytes =
            serde_json::to_vec(&payload).expect("QR payload is always serializable");
        let signature = self.signing_key.sign(&payload_bytes);
        let token = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(&payload_bytes),
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        );
        (token, expires_at)
    }

    pub fn verify(&self, token: &str, now: DateTime<Utc>) -> Result<QrPayload, QrVerifyError> {
        let (payload_b64, signature_b64) = token.split_once('.').ok_or(QrVerifyError::Malformed)?;
        let payload_bytes = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| QrVerifyError::Malformed)?;
        let signature_bytes = URL_SAFE_NO_PAD
            .decode(signature_b64)
            .map_err(|_| QrVerifyError::Malformed)?;
        let signature =
            Signature::from_slice(&signature_bytes).map_err(|_| QrVerifyError::Malformed)?;

        self.verifying_key
            .verify(&payload_bytes, &signature)
            .map_err(|_| QrVerifyError::BadSignature)?;

        let payload: QrPayload =
            serde_json::from_slice(&payload_bytes).map_err(|_| QrVerifyError::Malformed)?;
        if payload.v != TOKEN_VERSION {
            return Err(QrVerifyError::UnsupportedVersion);
        }

        let now = now.timestamp();
        if payload.exp + CLOCK_SKEW_SECS < now {
            return Err(QrVerifyError::Expired);
        }
        if payload.iat - CLOCK_SKEW_SECS > now {
            return Err(QrVerifyError::NotYetValid);
        }

        Ok(payload)
    }

    pub fn public_key_base64(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.verifying_key.as_bytes())
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn default_ttl_secs(&self) -> i64 {
        self.default_ttl_secs
    }

    pub fn max_ttl_secs(&self) -> i64 {
        MAX_TTL_SECS
    }
}

pub fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn decode_seed(encoded: &str) -> Result<[u8; 32]> {
    let encoded = encoded.trim();
    let bytes = if encoded.len() == 64 && encoded.chars().all(|c| c.is_ascii_hexdigit()) {
        hex::decode(encoded).context("TICKET_SIGNING_KEY is not valid hex")?
    } else {
        URL_SAFE_NO_PAD
            .decode(encoded)
            .or_else(|_| STANDARD.decode(encoded))
            .context("TICKET_SIGNING_KEY must be hex or base64")?
    };
    if bytes.len() != 32 {
        bail!(
            "TICKET_SIGNING_KEY must decode to exactly 32 bytes (got {})",
            bytes.len()
        );
    }
    let mut seed = [0_u8; 32];
    seed.copy_from_slice(&bytes);
    Ok(seed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn signer() -> TicketSigner {
        TicketSigner::new([7_u8; 32], 120)
    }

    #[test]
    fn round_trip() {
        let signer = signer();
        let ticket_id = Uuid::new_v4();
        let event_id = Uuid::new_v4();
        let (token, expires_at) = signer.issue(ticket_id, event_id, None);
        assert!(expires_at > Utc::now());

        let payload = signer.verify(&token, Utc::now()).unwrap();
        assert_eq!(payload.tid, ticket_id);
        assert_eq!(payload.eid, event_id);
        assert_eq!(payload.v, TOKEN_VERSION);
    }

    #[test]
    fn rejects_tampering() {
        let signer = signer();
        let (token, _) = signer.issue(Uuid::new_v4(), Uuid::new_v4(), None);
        let mut tampered = token.into_bytes();
        let index = tampered.len() / 2;
        tampered[index] = if tampered[index] == b'a' { b'b' } else { b'a' };
        let tampered = String::from_utf8(tampered).unwrap();
        assert!(matches!(
            signer.verify(&tampered, Utc::now()),
            Err(QrVerifyError::Malformed | QrVerifyError::BadSignature)
        ));
    }

    #[test]
    fn rejects_expired_tokens() {
        let signer = signer();
        let (token, _) = signer.issue(Uuid::new_v4(), Uuid::new_v4(), Some(30));
        let future = Utc::now() + Duration::seconds(30 + CLOCK_SKEW_SECS + 1);
        assert_eq!(signer.verify(&token, future), Err(QrVerifyError::Expired));
    }

    #[test]
    fn offline_verification_uses_scan_time() {
        let signer = signer();
        let issued_at = Utc::now();
        let (token, _) = signer.issue(Uuid::new_v4(), Uuid::new_v4(), Some(30));
        // Synced much later, but the handler scanned it while the token was fresh.
        assert!(signer.verify(&token, issued_at).is_ok());
        assert_eq!(
            signer.verify(&token, issued_at + Duration::seconds(300)),
            Err(QrVerifyError::Expired)
        );
    }

    #[test]
    fn rejects_tokens_from_another_key() {
        let issuer = signer();
        let verifier = TicketSigner::new([9_u8; 32], 120);
        let (token, _) = issuer.issue(Uuid::new_v4(), Uuid::new_v4(), None);
        assert_eq!(
            verifier.verify(&token, Utc::now()),
            Err(QrVerifyError::BadSignature)
        );
    }

    #[test]
    fn public_key_is_stable_and_32_bytes() {
        let signer = signer();
        let key = signer.public_key_base64();
        let bytes = URL_SAFE_NO_PAD.decode(&key).unwrap();
        assert_eq!(bytes.len(), 32);
        assert_eq!(signer.key_id(), signer.key_id());
        assert_eq!(key, signer.public_key_base64());
    }

    #[test]
    fn ttl_is_clamped() {
        let signer = signer();
        let (_, expires_at) = signer.issue(Uuid::new_v4(), Uuid::new_v4(), Some(99_999));
        let ttl = (expires_at - Utc::now()).num_seconds();
        assert!(ttl <= MAX_TTL_SECS + 1);
        assert!(ttl >= MAX_TTL_SECS - 2);
    }

    #[test]
    fn seed_accepts_hex_and_base64() {
        let seed = [3_u8; 32];
        assert_eq!(decode_seed(&hex::encode(seed)).unwrap(), seed);
        assert_eq!(decode_seed(&URL_SAFE_NO_PAD.encode(seed)).unwrap(), seed);
        assert!(decode_seed("too-short").is_err());
    }

    #[test]
    fn hash_token_is_deterministic() {
        assert_eq!(hash_token("abc"), hash_token("abc"));
        assert_ne!(hash_token("abc"), hash_token("abd"));
    }
}
