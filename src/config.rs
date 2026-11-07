use std::env;
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result, bail};

pub const DEFAULT_JWT_SECRET: &str = "dev-only-insecure-jwt-secret-change-me";

#[derive(Clone, Debug)]
pub struct FcmConfig {
    pub project_id: String,
    pub client_email: String,
    pub private_key: String,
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
    pub open_meteo_base: String,
    pub ticket_signing_key: Option<String>,
    pub qr_ttl_secs: i64,
    pub run_workers: bool,
    pub seoul_sync_interval: Duration,
    pub weather_refresh_interval: Duration,
    pub notification_interval: Duration,
    pub fcm: Option<FcmConfig>,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let app_env = env_string("APP_ENV", "development");
        let jwt_secret = env_string("JWT_SECRET", DEFAULT_JWT_SECRET);
        let dev_auth_enabled = env_bool("DEV_AUTH_ENABLED", app_env != "production")?;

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

        let fcm_project_id = optional_env("FCM_PROJECT_ID");
        let fcm_client_email = optional_env("FCM_CLIENT_EMAIL");
        let fcm_private_key = optional_env("FCM_PRIVATE_KEY");
        let fcm = match (fcm_project_id, fcm_client_email, fcm_private_key) {
            (None, None, None) => None,
            (Some(project_id), Some(client_email), Some(private_key)) => {
                Some(FcmConfig {
                    project_id,
                    client_email,
                    // Env files commonly store the PEM with literal \n sequences.
                    private_key: private_key.replace("\\n", "\n"),
                })
            }
            _ => bail!(
                "FCM is partially configured: set FCM_PROJECT_ID, FCM_CLIENT_EMAIL and FCM_PRIVATE_KEY together"
            ),
        };

        let config = Self {
            app_env,
            database_url: env_string(
                "DATABASE_URL",
                "postgres://postgres:postgres@localhost:5432/wesclass",
            ),
            bind_addr,
            jwt_secret,
            jwt_ttl_hours: env_parse("JWT_TTL_HOURS", 24_i64)?,
            dev_auth_enabled,
            admin_emails,
            cors_origins,
            firebase_project_id: optional_env("FIREBASE_PROJECT_ID"),
            seoul_api_key: optional_env("SEOUL_OPEN_API_KEY"),
            seoul_api_base: env_string("SEOUL_API_BASE", "http://openapi.seoul.go.kr:8088"),
            open_meteo_base: env_string("OPEN_METEO_BASE", "https://api.open-meteo.com"),
            ticket_signing_key: optional_env("TICKET_SIGNING_KEY"),
            qr_ttl_secs: env_parse::<i64>("QR_TTL_SECS", 120)?.clamp(30, 300),
            run_workers: env_bool("RUN_WORKERS", true)?,
            seoul_sync_interval: Duration::from_secs(
                env_parse::<u64>("SEOUL_SYNC_INTERVAL_SECS", 21_600)?.max(60),
            ),
            weather_refresh_interval: Duration::from_secs(
                env_parse::<u64>("WEATHER_REFRESH_INTERVAL_SECS", 1_800)?.max(60),
            ),
            notification_interval: Duration::from_secs(
                env_parse::<u64>("NOTIFICATION_INTERVAL_SECS", 15)?.max(5),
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
            admin_emails: Vec::new(),
            cors_origins: vec!["*".to_string()],
            firebase_project_id: None,
            seoul_api_key: None,
            seoul_api_base: "http://127.0.0.1:9".to_string(),
            open_meteo_base: "http://127.0.0.1:9".to_string(),
            ticket_signing_key: None,
            qr_ttl_secs: 120,
            run_workers: false,
            seoul_sync_interval: Duration::from_secs(21_600),
            weather_refresh_interval: Duration::from_secs(1_800),
            notification_interval: Duration::from_secs(15),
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
}
