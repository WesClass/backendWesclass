use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde::{Deserialize, Serialize};

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::models::{Notification, OrganizerProfile, PushTokenView, User};
use crate::services::notifications;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/me", get(get_me).patch(update_me))
        .route(
            "/me/push-token",
            post(register_push_token).delete(delete_push_token),
        )
        .route("/me/notifications", get(list_notifications))
        .route("/me/notifications/{id}/read", post(mark_notification_read))
}

#[derive(Debug, Serialize)]
struct MeResponse {
    user: User,
    organizer_profile: Option<OrganizerProfile>,
    unread_notifications: i64,
}

async fn get_me(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<MeResponse>> {
    let organizer_profile = sqlx::query_as::<_, OrganizerProfile>(
        "SELECT * FROM organizer_profiles WHERE user_id = $1",
    )
    .bind(user.id)
    .fetch_optional(&state.db)
    .await?;
    let unread_notifications = notifications::unread_count(&state.db, user.id).await?;

    Ok(Json(MeResponse {
        user,
        organizer_profile,
        unread_notifications,
    }))
}

#[derive(Debug, Deserialize)]
struct UpdateMeRequest {
    display_name: Option<String>,
    photo_url: Option<String>,
}

async fn update_me(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<UpdateMeRequest>,
) -> ApiResult<Json<User>> {
    let display_name = match request.display_name {
        Some(name) => {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 120 {
                return Err(AppError::validation(
                    "display_name must be between 1 and 120 characters",
                ));
            }
            Some(name.to_string())
        }
        None => None,
    };
    let photo_url = request.photo_url.map(|url| url.trim().to_string());

    let updated = sqlx::query_as::<_, User>(
        r#"
        UPDATE users
        SET display_name = COALESCE($2, display_name),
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
    .bind(display_name)
    .bind(photo_url)
    .fetch_one(&state.db)
    .await?;

    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
struct PushTokenRequest {
    token: String,
    platform: Option<String>,
}

async fn register_push_token(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<PushTokenRequest>,
) -> ApiResult<Json<PushTokenView>> {
    let token = request.token.trim();
    if token.is_empty() || token.chars().count() > 4_096 {
        return Err(AppError::validation("A valid device token is required"));
    }
    let platform = request
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|platform| !platform.is_empty())
        .unwrap_or("android");
    if platform.chars().count() > 32 {
        return Err(AppError::validation("platform is too long"));
    }

    let view = sqlx::query_as::<_, PushTokenView>(
        r#"
        INSERT INTO push_tokens (user_id, token, platform, is_active)
        VALUES ($1, $2, $3, TRUE)
        ON CONFLICT (token) DO UPDATE SET
            user_id = EXCLUDED.user_id,
            platform = EXCLUDED.platform,
            is_active = TRUE,
            updated_at = now()
        RETURNING id, platform, is_active, created_at, updated_at
        "#,
    )
    .bind(user.id)
    .bind(token)
    .bind(platform)
    .fetch_one(&state.db)
    .await?;

    Ok(Json(view))
}

#[derive(Debug, Deserialize)]
struct DeletePushTokenRequest {
    token: String,
}

async fn delete_push_token(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<DeletePushTokenRequest>,
) -> ApiResult<StatusCode> {
    sqlx::query("DELETE FROM push_tokens WHERE token = $1 AND user_id = $2")
        .bind(request.token.trim())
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
        // Also accept already-read notifications as success (idempotent).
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
