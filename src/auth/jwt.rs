use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{ApiResult, AppError};
use crate::models::{User, UserRole};

pub const ISSUER: &str = "wesclass-api";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    pub role: UserRole,
    pub iss: String,
    pub iat: i64,
    pub exp: i64,
}

#[derive(Clone)]
pub struct JwtService {
    encoding: EncodingKey,
    decoding: DecodingKey,
    validation: Validation,
    ttl_seconds: i64,
}

impl JwtService {
    pub fn new(secret: &str, ttl_hours: i64) -> Self {
        let mut validation = Validation::new(Algorithm::HS256);
        validation.set_issuer(&[ISSUER]);
        validation.leeway = 30;
        validation.validate_exp = true;

        Self {
            encoding: EncodingKey::from_secret(secret.as_bytes()),
            decoding: DecodingKey::from_secret(secret.as_bytes()),
            validation,
            ttl_seconds: ttl_hours.max(1) * 3_600,
        }
    }

    pub fn issue(&self, user: &User) -> ApiResult<(String, i64)> {
        let now = Utc::now().timestamp();
        let claims = Claims {
            sub: user.id,
            role: user.role,
            iss: ISSUER.to_string(),
            iat: now,
            exp: now + self.ttl_seconds,
        };
        let token = encode(&Header::new(Algorithm::HS256), &claims, &self.encoding)
            .map_err(AppError::internal)?;
        Ok((token, self.ttl_seconds))
    }

    pub fn decode(&self, token: &str) -> ApiResult<Claims> {
        decode::<Claims>(token, &self.decoding, &self.validation)
            .map(|data| data.claims)
            .map_err(|error| match error.kind() {
                jsonwebtoken::errors::ErrorKind::ExpiredSignature => {
                    AppError::unauthorized("Session expired")
                }
                _ => AppError::unauthorized("Invalid or expired session token"),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn test_user() -> User {
        User {
            id: Uuid::new_v4(),
            firebase_uid: "test-uid".to_string(),
            email: "user@example.com".to_string(),
            name: "Test User".to_string(),
            photo_url: None,
            role: UserRole::Attendee,
            organizer_id: None,
            is_active: true,
            last_login_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn issues_and_decodes_tokens() {
        let service = JwtService::new("a-secret-that-is-long-enough-for-testing", 1);
        let user = test_user();
        let (token, ttl) = service.issue(&user).unwrap();
        assert_eq!(ttl, 3_600);

        let claims = service.decode(&token).unwrap();
        assert_eq!(claims.sub, user.id);
        assert_eq!(claims.role, UserRole::Attendee);
        assert_eq!(claims.iss, ISSUER);
    }

    #[test]
    fn rejects_tokens_from_another_secret() {
        let issuer = JwtService::new("secret-number-one-long-enough-for-tests", 1);
        let verifier = JwtService::new("secret-number-two-long-enough-for-tests", 1);
        let (token, _) = issuer.issue(&test_user()).unwrap();
        assert!(verifier.decode(&token).is_err());
    }

    #[test]
    fn rejects_garbage() {
        let service = JwtService::new("a-secret-that-is-long-enough-for-testing", 1);
        assert!(service.decode("not-a-token").is_err());
    }
}
