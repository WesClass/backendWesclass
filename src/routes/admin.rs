use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath};
use crate::models::{SyncRun, User, UserRole};
use crate::services::seoul::SeoulClient;
use crate::services::weather;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/admin/users/{id}/role", patch(update_role))
        .route("/admin/sync/seoul", post(trigger_seoul_sync))
        .route("/admin/sync/weather", post(trigger_weather_refresh))
        .route("/admin/sync-runs", get(list_sync_runs))
        .route("/admin/stats", get(get_stats))
}

fn require_admin(user: &User) -> ApiResult<()> {
    if user.role == UserRole::Admin {
        Ok(())
    } else {
        Err(AppError::forbidden("Admin access is required"))
    }
}

#[derive(Debug, Deserialize)]
struct UpdateRoleRequest {
    role: UserRole,
}

async fn update_role(
    State(state): State<AppState>,
    CurrentUser(admin): CurrentUser,
    ApiPath(user_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<UpdateRoleRequest>,
) -> ApiResult<Json<User>> {
    require_admin(&admin)?;
    if admin.id == user_id && request.role != UserRole::Admin {
        return Err(AppError::conflict("You cannot remove your own admin role"));
    }

    let mut tx = state.db.begin().await?;
    let updated = sqlx::query_as::<_, User>(
        "UPDATE users SET role = $2, updated_at = now() WHERE id = $1 RETURNING *",
    )
    .bind(user_id)
    .bind(request.role)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::not_found("User not found"))?;

    if updated.role == UserRole::Organizer {
        sqlx::query(
            r#"
            INSERT INTO organizer_profiles (user_id, organization_name)
            VALUES ($1, $2)
            ON CONFLICT (user_id) DO NOTHING
            "#,
        )
        .bind(updated.id)
        .bind(&updated.display_name)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    Ok(Json(updated))
}

async fn trigger_seoul_sync(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    require_admin(&user)?;
    let key = state
        .config
        .seoul_api_key
        .clone()
        .ok_or_else(|| AppError::validation("SEOUL_OPEN_API_KEY is not configured"))?;

    let client = SeoulClient::new(state.http.clone(), state.config.seoul_api_base.clone(), key);
    let pool = state.db.clone();
    tokio::spawn(async move {
        match client.sync(&pool).await {
            Ok(outcome) => tracing::info!(?outcome, "manual Seoul sync finished"),
            Err(error) => tracing::error!(error = %error, "manual Seoul sync failed"),
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "status": "started", "source": "seoul_open_data" })),
    ))
}

async fn trigger_weather_refresh(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    require_admin(&user)?;
    let pool = state.db.clone();
    let http = state.http.clone();
    let base = state.config.open_meteo_base.clone();
    tokio::spawn(async move {
        match weather::refresh_due(&pool, &http, &base).await {
            Ok(refreshed) => tracing::info!(refreshed, "manual weather refresh finished"),
            Err(error) => tracing::error!(error = %error, "manual weather refresh failed"),
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "status": "started", "source": "open_meteo" })),
    ))
}

async fn list_sync_runs(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<SyncRun>>> {
    require_admin(&user)?;
    let runs =
        sqlx::query_as::<_, SyncRun>("SELECT * FROM sync_runs ORDER BY started_at DESC LIMIT 50")
            .fetch_all(&state.db)
            .await?;
    Ok(Json(runs))
}

#[derive(Debug, FromRow, Serialize)]
struct AdminStats {
    users: i64,
    published_events: i64,
    active_bookings: i64,
    checked_in_tickets: i64,
    pending_notifications: i64,
    failed_notifications: i64,
}

#[derive(Debug, Serialize)]
struct AdminStatsResponse {
    #[serde(flatten)]
    stats: AdminStats,
    server_time: DateTime<Utc>,
}

async fn get_stats(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<AdminStatsResponse>> {
    require_admin(&user)?;
    let stats = sqlx::query_as::<_, AdminStats>(
        r#"
        SELECT
            (SELECT COUNT(*) FROM users) AS users,
            (SELECT COUNT(*) FROM events WHERE status = 'published') AS published_events,
            (SELECT COUNT(*) FROM bookings WHERE status <> 'cancelled') AS active_bookings,
            (SELECT COUNT(*) FROM tickets WHERE status = 'checked_in') AS checked_in_tickets,
            (SELECT COUNT(*) FROM notifications WHERE push_status = 'pending') AS pending_notifications,
            (SELECT COUNT(*) FROM notifications WHERE push_status = 'failed') AS failed_notifications
        "#,
    )
    .fetch_one(&state.db)
    .await?;

    Ok(Json(AdminStatsResponse {
        stats,
        server_time: Utc::now(),
    }))
}
