use axum::Json;
use axum::extract::State;
use axum::routing::get;
use serde_json::{Value, json};

use crate::error::ApiResult;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
}

async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "wesclass-backend",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn ready(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let database: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&state.db).await?;
    Ok(Json(json!({
        "status": "ready",
        "database": database == 1,
        "firebase_auth_configured": state.config.firebase_project_id.is_some(),
        "fcm_configured": state.fcm.is_some(),
        "version": env!("CARGO_PKG_VERSION"),
    })))
}
