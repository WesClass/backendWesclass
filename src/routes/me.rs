use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::models::{DeviceTokenView, Notification, Organizer, User, UserRole};
use crate::routes::helpers::{ensure_no_nul, fetch_organizer};
use crate::services::notifications;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/me", get(get_me).patch(update_me))
        .route(
            "/me/device-tokens",
            post(register_device_token).delete(delete_device_token),
        )
        .route(
            "/me/push-token",
            post(register_device_token).delete(delete_device_token),
        )
        .route("/me/notifications", get(list_notifications))
        .route("/me/notifications/{id}/read", post(mark_notification_read))
        .route("/me/leave-organizer", post(leave_organizer))
}

/// Gate staff are added by an organizer without being asked first, so they can always leave and
/// become a normal attendee again. Organizers ask an admin instead (they own the agency's events).
async fn leave_organizer(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<User>> {
    if user.role != UserRole::Ticketing {
        return Err(AppError::conflict(
            "Only gate staff can leave an organizer here. Organizers ask an admin to remove their access.",
        ));
    }
    let updated = sqlx::query_as::<_, User>(
        r#"
        UPDATE users
        SET role = 'attendee', organizer_id = NULL, updated_at = now()
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    tracing::info!(
        user_id = %user.id,
        organizer_id = ?user.organizer_id,
        "gate staff left their organizer"
    );
    Ok(Json(updated))
}

#[derive(Debug, Serialize)]
struct MeResponse {
    user: User,
    organizer: Option<Organizer>,
    unread_notifications: i64,
}

async fn get_me(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<MeResponse>> {
    let organizer = match user.organizer_id {
        Some(organizer_id) => fetch_organizer(&state.db, organizer_id).await?,
        None => None,
    };
    let unread_notifications = notifications::unread_count(&state.db, user.id).await?;

    Ok(Json(MeResponse {
        user,
        organizer,
        unread_notifications,
    }))
}

#[derive(Debug, Deserialize)]
struct UpdateMeRequest {
    #[serde(alias = "display_name")]
    name: Option<String>,
    photo_url: Option<String>,
}

async fn update_me(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<UpdateMeRequest>,
) -> ApiResult<Json<User>> {
    let name = match request.name {
        Some(name) => {
            let name = name.trim();
            ensure_no_nul(name, "name")?;
            if name.is_empty() || name.chars().count() > 120 {
                return Err(AppError::validation(
                    "name must be between 1 and 120 characters",
                ));
            }
            Some(name.to_string())
        }
        None => None,
    };
    let photo_url = request.photo_url.map(|url| url.trim().to_string());
    if let Some(url) = photo_url.as_deref() {
        ensure_no_nul(url, "photo_url")?;
        if !url.is_empty() && !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(AppError::validation(
                "photo_url must be an http(s) URL or an empty string",
            ));
        }
    }

    let updated = sqlx::query_as::<_, User>(
        r#"
        UPDATE users
        SET name = COALESCE($2, name),
            photo_url = CASE
                WHEN $3::text IS NULL THEN photo_url
                WHEN $3 = '' THEN NULL
                ELSE $3
            END,
            updated_at = now()
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(user.id)
    .bind(name)
    .bind(photo_url)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
struct DeviceTokenRequest {
    #[serde(alias = "token")]
    fcm_token: String,
    platform: Option<String>,
}

async fn register_device_token(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<DeviceTokenRequest>,
) -> ApiResult<Json<DeviceTokenView>> {
    let fcm_token = request.fcm_token.trim();
    ensure_no_nul(fcm_token, "fcm_token")?;
    if fcm_token.is_empty() || fcm_token.chars().count() > 4_096 {
        return Err(AppError::validation("A valid fcm_token is required"));
    }
    let platform = request
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("android");
    if platform != "android" {
        return Err(AppError::validation("platform must be android"));
    }

    let view = sqlx::query_as::<_, DeviceTokenView>(
        r#"
        INSERT INTO device_tokens (user_id, fcm_token, platform)
        VALUES ($1, $2, $3)
        ON CONFLICT (fcm_token) DO UPDATE SET
            platform = EXCLUDED.platform,
            updated_at = now()
        WHERE device_tokens.user_id = EXCLUDED.user_id
        RETURNING id, platform, created_at, updated_at
        "#,
    )
    .bind(user.id)
    .bind(fcm_token)
    .bind(platform)
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(|| {
        AppError::conflict(
            "This device token is already registered to another account; unregister it first",
        )
    })?;
    Ok(Json(view))
}

#[derive(Debug, Deserialize)]
struct DeleteDeviceTokenRequest {
    #[serde(alias = "token")]
    fcm_token: String,
}

async fn delete_device_token(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<DeleteDeviceTokenRequest>,
) -> ApiResult<StatusCode> {
    let fcm_token = request.fcm_token.trim();
    ensure_no_nul(fcm_token, "fcm_token")?;
    sqlx::query("DELETE FROM device_tokens WHERE fcm_token = $1 AND user_id = $2")
        .bind(fcm_token)
        .bind(user.id)
        .execute(&state.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct NotificationQuery {
    unread: Option<bool>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
struct NotificationList {
    data: Vec<Notification>,
    unread: i64,
}

async fn list_notifications(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiQuery(query): ApiQuery<NotificationQuery>,
) -> ApiResult<Json<NotificationList>> {
    let data = notifications::list_for_user(
        &state.db,
        user.id,
        query.unread.unwrap_or(false),
        query.limit.unwrap_or(50),
    )
    .await?;
    let unread = notifications::unread_count(&state.db, user.id).await?;
    Ok(Json(NotificationList { data, unread }))
}

async fn mark_notification_read(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(notification_id): ApiPath<uuid::Uuid>,
) -> ApiResult<StatusCode> {
    let marked = notifications::mark_read(&state.db, user.id, notification_id).await?;
    if !marked {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM notifications WHERE id = $1 AND user_id = $2)",
        )
        .bind(notification_id)
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
        if !exists {
            return Err(AppError::not_found("Notification not found"));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
