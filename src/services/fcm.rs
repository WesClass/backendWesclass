use std::collections::HashMap;
use std::time::Duration;

use chrono::Utc;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::config::FcmConfig;

const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";

#[derive(Debug)]
pub enum FcmOutcome {
    Sent,
    /// Token is no longer registered; the caller should deactivate it.
    Unregistered,
    Failed(String),
}

struct CachedAccessToken {
    access_token: String,
    expires_at: chrono::DateTime<Utc>,
}

pub struct FcmClient {
    http: reqwest::Client,
    config: FcmConfig,
    access_token: Mutex<Option<CachedAccessToken>>,
}

impl FcmClient {
    pub fn new(config: FcmConfig, http: reqwest::Client) -> Self {
        Self {
            http,
            config,
            access_token: Mutex::new(None),
        }
    }

    pub async fn send(
        &self,
        device_token: &str,
        title: &str,
        body: &str,
        data: &HashMap<String, String>,
    ) -> FcmOutcome {
        let access_token = match self.access_token().await {
            Ok(token) => token,
            Err(error) => return FcmOutcome::Failed(error),
        };

        let url = format!(
            "https://fcm.googleapis.com/v1/projects/{}/messages:send",
            self.config.project_id
        );
        let payload = json!({
            "message": {
                "token": device_token,
                "notification": { "title": title, "body": body },
                "data": data,
                "android": {
                    "priority": "high",
                    "notification": { "channel_id": "wesclass_alerts" }
                }
            }
        });

        let response = self
            .http
            .post(url)
            .bearer_auth(access_token)
            .json(&payload)
            .timeout(Duration::from_secs(10))
            .send()
            .await;

        let response = match response {
            Ok(response) => response,
            Err(error) => return FcmOutcome::Failed(format!("FCM request failed: {error}")),
        };

        let status = response.status();
        if status.is_success() {
            return FcmOutcome::Sent;
        }

        let body = response.text().await.unwrap_or_default();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            // Force a fresh OAuth token next time.
            *self.access_token.lock().await = None;
        }

        if status == reqwest::StatusCode::NOT_FOUND
            || body.contains("UNREGISTERED")
            || body.contains("not a valid FCM registration token")
            || body.contains("Requested entity was not found")
        {
            return FcmOutcome::Unregistered;
        }

        let snippet = body.chars().take(300).collect::<String>();
        FcmOutcome::Failed(format!("FCM returned {status}: {snippet}"))
    }

    async fn access_token(&self) -> Result<String, String> {
        {
            let cached = self.access_token.lock().await;
            if let Some(cached) = cached.as_ref()
                && cached.expires_at > Utc::now() + chrono::Duration::seconds(60)
            {
                return Ok(cached.access_token.clone());
            }
        }

        let now = Utc::now();
        #[derive(Serialize)]
        struct AssertionClaims<'a> {
            iss: &'a str,
            scope: &'static str,
            aud: &'static str,
            iat: i64,
            exp: i64,
        }

        let claims = AssertionClaims {
            iss: &self.config.client_email,
            scope: FCM_SCOPE,
            aud: GOOGLE_TOKEN_URL,
            iat: now.timestamp(),
            exp: (now + chrono::Duration::hours(1)).timestamp(),
        };
        let key = EncodingKey::from_rsa_pem(self.config.private_key.as_bytes())
            .map_err(|error| format!("FCM private key is invalid: {error}"))?;
        let assertion = encode(&Header::new(Algorithm::RS256), &claims, &key)
            .map_err(|error| format!("could not sign FCM OAuth assertion: {error}"))?;

        let response = self
            .http
            .post(GOOGLE_TOKEN_URL)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
            ])
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| format!("FCM OAuth request failed: {error}"))?;

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("FCM OAuth returned {status}: {body}"));
        }

        let parsed: Value = serde_json::from_str(&body)
            .map_err(|error| format!("FCM OAuth returned invalid JSON: {error}"))?;
        let access_token = parsed
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "FCM OAuth response is missing access_token".to_string())?
            .to_string();
        let expires_in = parsed
            .get("expires_in")
            .and_then(Value::as_i64)
            .unwrap_or(3_600)
            .clamp(60, 3_600);

        *self.access_token.lock().await = Some(CachedAccessToken {
            access_token: access_token.clone(),
            expires_at: now + chrono::Duration::seconds(expires_in),
        });

        Ok(access_token)
    }
}
