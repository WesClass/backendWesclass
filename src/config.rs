use std::env;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const DEFAULT_JWT_SECRET: &str = "dev-only-insecure-jwt-secret-change-me";

#[derive(Clone, Debug)]
pub struct FcmConfig {
    pub project_id: String,
    pub client_email: String,
    pub private_key: String,
}

impl FcmConfig {
    fn from_env() -> Result<Option<Self>> {
        // Preferred: point at the service-account JSON downloaded from Firebase.
        if let Some(path) = optional_env("FCM_SERVICE_ACCOUNT_PATH") {
            let contents = std::fs::read_to_string(&path)
                .with_context(|| format!("could not read FCM_SERVICE_ACCOUNT_PATH at {path:?}"))?;
            return Ok(Some(Self::from_json(&contents)?));
        }
        if let Some(raw) = optional_env("FCM_SERVICE_ACCOUNT_JSON") {
            return Ok(Some(Self::from_json(&raw)?));
        }

        let project_id = optional_env("FCM_PROJECT_ID");
        let client_email = optional_env("FCM_CLIENT_EMAIL");
        let private_key = optional_env("FCM_PRIVATE_KEY");
        match (project_id, client_email, private_key) {
            (None, None, None) => Ok(None),
            (Some(project_id), Some(client_email), Some(private_key)) => Ok(Some(Self {
                project_id,
                client_email,
                // Env files commonly store the PEM with literal backslash-n sequences.
                private_key: private_key.replace("\\n", "\n"),
            })),
            _ => bail!(
                "FCM is partially configured: use FCM_SERVICE_ACCOUNT_PATH, or set FCM_PROJECT_ID, FCM_CLIENT_EMAIL and FCM_PRIVATE_KEY together"
            ),
        }
    }

    fn from_json(raw: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct ServiceAccount {
            project_id: String,
            client_email: String,
            private_key: String,
        }

        let account: ServiceAccount =
            serde_json::from_str(raw).context("FCM service account is not valid JSON")?;
        if account.project_id.trim().is_empty()
            || account.client_email.trim().is_empty()
            || account.private_key.trim().is_empty()
        {
            bail!("FCM service account JSON is missing project_id, client_email or private_key");
        }
        Ok(Self {
            project_id: account.project_id.trim().to_string(),
            client_email: account.client_email.trim().to_string(),
            private_key: account.private_key.replace("\\n", "\n"),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub app_env: String,
    pub database_url: String,
    pub bind_addr: SocketAddr,
    pub jwt_secret: String,
    pub jwt_ttl_hours: i64,
    pub dev_auth_enabled: bool,
    pub admin_emails: Vec<String>,
    pub cors_origins: Vec<String>,
    pub firebase_project_id: Option<String>,
    pub seoul_api_key: Option<String>,
    pub seoul_api_base: String,
    /// Kakao Local REST key for `GET /geo/search`. Server-only; the search is disabled when unset.
    pub kakao_rest_api_key: Option<String>,
    pub open_meteo_base: String,
    pub qr_period_secs: i64,
    pub run_workers: bool,
    pub seoul_sync_interval: Duration,
    pub weather_refresh_interval: Duration,
    pub fcm: Option<FcmConfig>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let app_env = env_string("APP_ENV", "development");
        let jwt_secret = env_string("JWT_SECRET", DEFAULT_JWT_SECRET);
        let dev_auth_enabled = env_bool("DEV_AUTH_ENABLED", false)?;

        let bind_addr = env_string("BIND_ADDR", "0.0.0.0:8080")
            .parse::<SocketAddr>()
            .context("BIND_ADDR must be a valid socket address, e.g. 0.0.0.0:8080")?;

        let admin_emails = split_csv(&env_string("ADMIN_EMAILS", ""))
            .into_iter()
            .map(|email| email.to_ascii_lowercase())
            .collect();

        let cors_origins = {
            let origins = split_csv(&env_string("CORS_ORIGINS", "*"));
            if origins.is_empty() {
                vec!["*".to_string()]
            } else {
                origins
            }
        };

        let fcm = FcmConfig::from_env()?;
        // A configured Firebase service account also tells us the project ID used to
        // validate Google/Firebase ID tokens.
        let firebase_project_id = optional_env("FIREBASE_PROJECT_ID")
            .or_else(|| fcm.as_ref().map(|config| config.project_id.clone()));

        let config = Self {
            app_env,
            database_url: env_string(
                "DATABASE_URL",
                "postgres://postgres:postgres@localhost:5432/seoroute",
            ),
            bind_addr,
            jwt_secret,
            jwt_ttl_hours: env_parse("JWT_TTL_HOURS", 24_i64)?,
            dev_auth_enabled,
            admin_emails,
            cors_origins,
            firebase_project_id,
            seoul_api_key: optional_env("SEOUL_OPEN_API_KEY"),
            seoul_api_base: env_string("SEOUL_API_BASE", "http://openapi.seoul.go.kr:8088"),
            kakao_rest_api_key: optional_env("KAKAO_REST_API_KEY"),
            open_meteo_base: env_string("OPEN_METEO_BASE", "https://api.open-meteo.com"),
            qr_period_secs: env_parse::<i64>("QR_PERIOD_SECS", 15)?.clamp(5, 60),
            run_workers: env_bool("RUN_WORKERS", true)?,
            seoul_sync_interval: Duration::from_secs(
                env_parse::<u64>("SEOUL_SYNC_INTERVAL_SECS", 21_600)?.max(60),
            ),
            weather_refresh_interval: Duration::from_secs(
                env_parse::<u64>("WEATHER_REFRESH_INTERVAL_SECS", 1_800)?.max(60),
            ),
            fcm,
        };

        config.validate()?;
        Ok(config)
    }

    /// Deterministic configuration for tests. No environment or network dependency.
    pub fn for_test() -> Self {
        Self {
            app_env: "test".to_string(),
            database_url: "postgres://unused".to_string(),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            jwt_secret: "test-jwt-secret-that-is-long-enough-for-tests".to_string(),
            jwt_ttl_hours: 1,
            dev_auth_enabled: true,
            admin_emails: vec!["admin@test.dev".to_string()],
            cors_origins: vec!["*".to_string()],
            firebase_project_id: None,
            seoul_api_key: None,
            seoul_api_base: "http://127.0.0.1:9".to_string(),
            kakao_rest_api_key: None,
            open_meteo_base: "http://127.0.0.1:9".to_string(),
            qr_period_secs: 15,
            run_workers: false,
            seoul_sync_interval: Duration::from_secs(21_600),
            weather_refresh_interval: Duration::from_secs(1_800),
            fcm: None,
        }
    }

    pub fn is_production(&self) -> bool {
        self.app_env == "production"
    }

    fn validate(&self) -> Result<()> {
        if self.jwt_secret.len() < 32 {
            bail!("JWT_SECRET must be at least 32 characters");
        }
        if self.is_production() {
            if self.jwt_secret == DEFAULT_JWT_SECRET {
                bail!("JWT_SECRET must be changed in production");
            }
            if self.dev_auth_enabled {
                bail!("DEV_AUTH_ENABLED must be false in production");
            }
        }
        Ok(())
    }
}

fn env_string(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn optional_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_parse<T>(key: &str, default: T) -> Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    match env::var(key) {
        Ok(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<T>()
            .map_err(|error| anyhow::anyhow!("{key} has invalid value {value:?}: {error}")),
        _ => Ok(default),
    }
}

fn env_bool(key: &str, default: bool) -> Result<bool> {
    match env::var(key) {
        Ok(value) => match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            other => bail!("{key} must be true/false, got {other:?}"),
        },
        Err(_) => Ok(default),
    }
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parser_ignores_empty_items() {
        assert_eq!(
            split_csv(" a@example.com, ,b@example.com "),
            vec!["a@example.com", "b@example.com"]
        );
        assert!(split_csv(" , ").is_empty());
    }

    #[test]
    fn test_config_is_not_production() {
        assert!(!Config::for_test().is_production());
    }

    #[test]
    fn parses_firebase_service_account_json() {
        let raw = r#"{
            "type": "service_account",
            "project_id": "seoroute-demo",
            "client_email": "firebase-adminsdk@seoroute-demo.iam.gserviceaccount.com",
            "private_key": "-----BEGIN PRIVATE KEY-----\nABC\n-----END PRIVATE KEY-----\n"
        }"#;
        let fcm = FcmConfig::from_json(raw).unwrap();
        assert_eq!(fcm.project_id, "seoroute-demo");
        assert_eq!(
            fcm.client_email,
            "firebase-adminsdk@seoroute-demo.iam.gserviceaccount.com"
        );
        assert!(fcm.private_key.contains('\n'));
    }

    #[test]
    fn rejects_incomplete_service_account_json() {
        let raw = r#"{"project_id":"seoroute-demo"}"#;
        assert!(FcmConfig::from_json(raw).is_err());
    }
}
