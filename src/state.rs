use std::sync::Arc;
use std::time::Duration;

use sqlx::PgPool;

use crate::auth::firebase::FirebaseVerifier;
use crate::auth::jwt::JwtService;
use crate::config::Config;
use crate::services::fcm::FcmClient;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: PgPool,
    pub jwt: Arc<JwtService>,
    pub firebase: Arc<FirebaseVerifier>,
    pub http: reqwest::Client,
    pub fcm: Option<Arc<FcmClient>>,
}

impl AppState {
    pub fn new(config: Config, db: PgPool) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("wesclass-backend/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()?;

        let firebase = FirebaseVerifier::new(config.firebase_project_id.clone(), http.clone());
        let fcm = config
            .fcm
            .clone()
            .map(|fcm_config| Arc::new(FcmClient::new(fcm_config, http.clone())));
        let jwt = JwtService::new(&config.jwt_secret, config.jwt_ttl_hours);

        Ok(Self {
            config: Arc::new(config),
            db,
            jwt: Arc::new(jwt),
            firebase: Arc::new(firebase),
            http,
            fcm,
        })
    }
}
