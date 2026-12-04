use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rand::rngs::OsRng;
use serde::Serialize;
use sha2::Sha256;
use uuid::Uuid;

pub const QR_ALGORITHM: &str = "HMAC-SHA256";

/// Accept authentic codes up to ~10 minutes stale so the gate can say "expired"
/// instead of "invalid" when someone shows an old screenshot.
const EXPIRED_LOOKBACK_WINDOWS: i64 = 40;
const EXPIRED_LOOKAHEAD_WINDOWS: i64 = 10;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QrCheck {
    /// The code matches the current window or one adjacent window.
    Valid { counter: i64 },
    /// The code was valid for a window older than the allowed skew.
    Expired,
    /// Signature/ticket id did not match.
    Invalid,
    /// Token was not in `ticket_id:hex_code` form.
    Malformed,
}

pub fn generate_ticket_secret() -> String {
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

pub fn counter_at(time: DateTime<Utc>, period_secs: i64) -> i64 {
    time.timestamp().div_euclid(period_secs.max(1))
}

pub fn code_for(secret: &str, counter: i64) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(counter.to_string().as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn token_for(ticket_id: Uuid, secret: &str, at: DateTime<Utc>, period_secs: i64) -> String {
    let counter = counter_at(at, period_secs);
    format!("{}:{}", ticket_id, code_for(secret, counter))
}

pub fn verify_token(
    token: &str,
    expected_ticket_id: Uuid,
    secret: &str,
    at: DateTime<Utc>,
    period_secs: i64,
) -> QrCheck {
    let Some((ticket_id, code)) = token.trim().split_once(':') else {
        return QrCheck::Malformed;
    };
    let Ok(ticket_id) = Uuid::parse_str(ticket_id.trim()) else {
        return QrCheck::Malformed;
    };
    if ticket_id != expected_ticket_id {
        return QrCheck::Invalid;
    }
    let Some(provided) = hex::decode(code.trim()).ok() else {
        return QrCheck::Malformed;
    };

    let current = counter_at(at, period_secs);
    for counter in (current - 1)..=(current + 1) {
        if code_matches(secret, counter, &provided) {
            return QrCheck::Valid { counter };
        }
    }
    // Distinguish a stale-but-authentic code from a forged one so the gate UI
    // can tell the attendee to refresh their QR instead of suspecting fraud.
    for counter in (current - EXPIRED_LOOKBACK_WINDOWS)..=(current + EXPIRED_LOOKAHEAD_WINDOWS) {
        if code_matches(secret, counter, &provided) {
            return QrCheck::Expired;
        }
    }
    QrCheck::Invalid
}

pub fn expires_at(at: DateTime<Utc>, period_secs: i64) -> DateTime<Utc> {
    let period = period_secs.max(1);
    let counter = counter_at(at, period);
    DateTime::from_timestamp((counter + 2) * period, 0).unwrap_or(at)
}

#[derive(Debug, Serialize)]
pub struct QrTokenView {
    pub ticket_id: Uuid,
    pub ticket_secret: String,
    pub algorithm: &'static str,
    pub period_secs: i64,
    pub counter: i64,
    pub token: String,
    pub expires_at: DateTime<Utc>,
}

pub fn qr_token_view(
    ticket_id: Uuid,
    secret: &str,
    at: DateTime<Utc>,
    period_secs: i64,
) -> QrTokenView {
    QrTokenView {
        ticket_id,
        ticket_secret: secret.to_string(),
        algorithm: QR_ALGORITHM,
        period_secs,
        counter: counter_at(at, period_secs),
        token: token_for(ticket_id, secret, at, period_secs),
        expires_at: expires_at(at, period_secs),
    }
}

fn code_matches(secret: &str, counter: i64, provided: &[u8]) -> bool {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(counter.to_string().as_bytes());
    mac.verify_slice(provided).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: i64 = 15;

    #[test]
    fn generates_and_verifies_current_token() {
        let secret = generate_ticket_secret();
        let ticket_id = Uuid::new_v4();
        let now = Utc::now();
        let token = token_for(ticket_id, &secret, now, PERIOD);
        assert!(matches!(
            verify_token(&token, ticket_id, &secret, now, PERIOD),
            QrCheck::Valid { .. }
        ));
    }

    #[test]
    fn accepts_adjacent_windows_for_clock_skew() {
        let secret = generate_ticket_secret();
        let ticket_id = Uuid::new_v4();
        let now = Utc::now();
        let token = token_for(ticket_id, &secret, now, PERIOD);
        let next = now + chrono::Duration::seconds(PERIOD);
        let previous = now - chrono::Duration::seconds(PERIOD);
        assert!(matches!(
            verify_token(&token, ticket_id, &secret, next, PERIOD),
            QrCheck::Valid { .. }
        ));
        assert!(matches!(
            verify_token(&token, ticket_id, &secret, previous, PERIOD),
            QrCheck::Valid { .. }
        ));
    }

    #[test]
    fn flags_stale_token_as_expired() {
        let secret = generate_ticket_secret();
        let ticket_id = Uuid::new_v4();
        let now = Utc::now();
        let token = token_for(ticket_id, &secret, now, PERIOD);
        let later = now + chrono::Duration::seconds(PERIOD * 5);
        assert_eq!(
            verify_token(&token, ticket_id, &secret, later, PERIOD),
            QrCheck::Expired
        );
    }

    #[test]
    fn stale_twenty_windows_is_expired() {
        let secret = generate_ticket_secret();
        let ticket_id = Uuid::new_v4();
        let now = Utc::now();
        let token = token_for(ticket_id, &secret, now, PERIOD);
        let later = now + chrono::Duration::seconds(PERIOD * 20);
        assert_eq!(
            verify_token(&token, ticket_id, &secret, later, PERIOD),
            QrCheck::Expired
        );
    }

    #[test]
    fn rejects_wrong_ticket_secret_and_tampering() {
        let secret = generate_ticket_secret();
        let other = generate_ticket_secret();
        let ticket_id = Uuid::new_v4();
        let now = Utc::now();
        let token = token_for(ticket_id, &secret, now, PERIOD);

        assert_eq!(
            verify_token(&token, Uuid::new_v4(), &secret, now, PERIOD),
            QrCheck::Invalid
        );
        assert_eq!(
            verify_token(&token, ticket_id, &other, now, PERIOD),
            QrCheck::Invalid
        );
        let tampered = format!("{}0", token);
        assert_ne!(
            verify_token(&tampered, ticket_id, &secret, now, PERIOD),
            QrCheck::Valid {
                counter: counter_at(now, PERIOD)
            }
        );
    }

    #[test]
    fn rejects_malformed_tokens() {
        let now = Utc::now();
        assert_eq!(
            verify_token("nope", Uuid::new_v4(), "secret", now, PERIOD),
            QrCheck::Malformed
        );
    }

    /// Shared fixture with the Android app's `DynamicQrTokenTest`: if both sides produce this exact
    /// code, a QR generated on the phone is accepted at the gate.
    const FIXTURE_SECRET: &str = "seoroute-test-secret";
    const FIXTURE_UNIX: i64 = 1_764_000_000;
    const FIXTURE_CODE: &str = "6ca934d09b5c5647ec8c50543bc76c89fd6540c69fe4d4909b8c4858766f569f";

    #[test]
    fn matches_android_qr_fixture() {
        let at = DateTime::from_timestamp(FIXTURE_UNIX, 0).unwrap();
        assert_eq!(counter_at(at, PERIOD), 117_600_000);
        assert_eq!(code_for(FIXTURE_SECRET, 117_600_000), FIXTURE_CODE);

        let ticket_id = Uuid::nil();
        let token = format!("{ticket_id}:{FIXTURE_CODE}");
        assert_eq!(token_for(ticket_id, FIXTURE_SECRET, at, PERIOD), token);
        assert!(matches!(
            verify_token(&token, ticket_id, FIXTURE_SECRET, at, PERIOD),
            QrCheck::Valid { .. }
        ));
        let next_window = at + chrono::Duration::seconds(PERIOD);
        assert!(matches!(
            verify_token(&token, ticket_id, FIXTURE_SECRET, next_window, PERIOD),
            QrCheck::Valid { .. }
        ));
        let stale = at + chrono::Duration::seconds(PERIOD * 5);
        assert_eq!(
            verify_token(&token, ticket_id, FIXTURE_SECRET, stale, PERIOD),
            QrCheck::Expired
        );
    }

    #[test]
    fn secret_is_32_bytes_hex() {
        let secret = generate_ticket_secret();
        assert_eq!(secret.len(), 64);
        assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
