use std::time::{Duration, Instant};

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::error::{ApiResult, AppError};

const GOOGLE_JWKS_URL: &str =
    "https://www.googleapis.com/service_accounts/v1/jwk/securetoken@system.gserviceaccount.com";
const JWKS_TTL: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone)]
pub struct FirebaseIdentity {
    pub uid: String,
    pub email: String,
    pub display_name: String,
    pub photo_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FirebaseClaims {
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    name: Option<String>,
    picture: Option<String>,
}

struct CachedJwks {
    fetched_at: Instant,
    jwks: JwkSet,
}

/// Verifies Firebase ID tokens against Google's public JWKS.
///
/// The verifier is a no-op error when `FIREBASE_PROJECT_ID` is not configured;
/// QA can use `/auth/dev` in that case (when explicitly enabled).
pub struct FirebaseVerifier {
    project_id: Option<String>,
    http: reqwest::Client,
    cache: RwLock<Option<CachedJwks>>,
}

impl FirebaseVerifier {
    pub fn new(project_id: Option<String>, http: reqwest::Client) -> Self {
        Self {
            project_id,
            http,
            cache: RwLock::new(None),
        }
    }

    pub async fn verify(&self, id_token: &str) -> ApiResult<FirebaseIdentity> {
        let project_id = self.project_id.as_deref().ok_or_else(|| {
            AppError::service_unavailable(
                "Firebase authentication is not configured on this server",
            )
        })?;

        let header = decode_header(id_token)
            .map_err(|_| AppError::unauthorized("Invalid Firebase token"))?;
        let kid = header
            .kid
            .ok_or_else(|| AppError::unauthorized("Firebase token is missing a key id"))?;

        let jwks = self.jwks().await?;
        let jwk = jwks
            .find(&kid)
            .ok_or_else(|| AppError::unauthorized("Firebase token signing key is unknown"))?;
        let key = DecodingKey::from_jwk(jwk)
            .map_err(|_| AppError::unauthorized("Firebase token signing key is invalid"))?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[project_id]);
        validation.set_issuer(&[format!("https://securetoken.google.com/{project_id}")]);
        validation.leeway = 30;

        let claims = decode::<FirebaseClaims>(id_token, &key, &validation)
            .map_err(|_| AppError::unauthorized("Invalid or expired Firebase token"))?
            .claims;

        if claims.sub.trim().is_empty() {
            return Err(AppError::unauthorized("Firebase token has no subject"));
        }
        if claims.email_verified != Some(true) {
            return Err(AppError::unauthorized(
                "Firebase account email address is not verified",
            ));
        }
        let email = claims
            .email
            .filter(|email| !email.trim().is_empty())
            .ok_or_else(|| AppError::unauthorized("Firebase account has no email address"))?;
        let email = email.trim().to_ascii_lowercase();
        let display_name = claims
            .name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| {
                email
                    .split('@')
                    .next()
                    .unwrap_or("WesClass User")
                    .to_string()
            });

        Ok(FirebaseIdentity {
            uid: claims.sub,
            email,
            display_name,
            photo_url: claims.picture.filter(|url| !url.trim().is_empty()),
        })
    }

    async fn jwks(&self) -> ApiResult<JwkSet> {
        {
            let cache = self.cache.read().await;
            if let Some(cached) = cache.as_ref()
                && cached.fetched_at.elapsed() < JWKS_TTL
            {
                return Ok(cached.jwks.clone());
            }
        }

        match self.fetch_jwks().await {
            Ok(jwks) => {
                let mut cache = self.cache.write().await;
                *cache = Some(CachedJwks {
                    fetched_at: Instant::now(),
                    jwks: jwks.clone(),
                });
                Ok(jwks)
            }
            Err(error) => {
                // Keep serving with a stale signing-key cache if Google is briefly unavailable.
                let cache = self.cache.read().await;
                if let Some(cached) = cache.as_ref() {
                    tracing::warn!(error = %error, "using stale Firebase JWKS cache");
                    Ok(cached.jwks.clone())
                } else {
                    Err(error)
                }
            }
        }
    }

    async fn fetch_jwks(&self) -> ApiResult<JwkSet> {
        let response = self
            .http
            .get(GOOGLE_JWKS_URL)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|error| {
                tracing::error!(error = %error, "failed to fetch Firebase JWKS");
                AppError::service_unavailable("Authentication provider is temporarily unavailable")
            })?;

        if !response.status().is_success() {
            tracing::error!(status = %response.status(), "Firebase JWKS returned an error");
            return Err(AppError::service_unavailable(
                "Authentication provider is temporarily unavailable",
            ));
        }

        response.json::<JwkSet>().await.map_err(|error| {
            tracing::error!(error = %error, "failed to parse Firebase JWKS");
            AppError::service_unavailable("Authentication provider returned an invalid response")
        })
    }
}
