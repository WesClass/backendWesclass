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
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::models::{Organizer, SyncRun, User, UserRole};
use crate::routes::helpers::{ensure_no_nul, trim_optional};
use crate::services::seoul::SeoulClient;
use crate::services::weather;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/admin/users/{id}/role", patch(update_role))
        .route("/admin/users", get(list_users))
        .route(
            "/admin/organizers",
            get(list_organizers).post(create_organizer),
        )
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
    organizer_id: Option<Uuid>,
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

    let target = sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("User not found"))?;

    let organizer_id = match request.role {
        UserRole::Organizer | UserRole::Ticketing => {
            let organizer_id = request
                .organizer_id
                .or(target.organizer_id)
                .ok_or_else(|| {
                    AppError::validation(
                        "organizer_id is required for organizer and ticketing roles",
                    )
                })?;
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM organizers WHERE id = $1)")
                    .bind(organizer_id)
                    .fetch_one(&state.db)
                    .await?;
            if !exists {
                return Err(AppError::not_found("Organizer not found"));
            }
            Some(organizer_id)
        }
        UserRole::Attendee | UserRole::Admin => {
            if request.organizer_id.is_some() {
                return Err(AppError::validation(
                    "organizer_id must be null or omitted for attendee/admin roles",
                ));
            }
            None
        }
    };

    let updated = sqlx::query_as::<_, User>(
        r#"
        UPDATE users
        SET role = $2, organizer_id = $3, updated_at = now()
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(user_id)
    .bind(request.role)
    .bind(organizer_id)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
struct UserQuery {
    role: Option<UserRole>,
    organizer_id: Option<Uuid>,
}

async fn list_users(
    State(state): State<AppState>,
    CurrentUser(admin): CurrentUser,
    ApiQuery(query): ApiQuery<UserQuery>,
) -> ApiResult<Json<Vec<User>>> {
    require_admin(&admin)?;
    let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new("SELECT * FROM users WHERE 1=1");
    if let Some(role) = query.role {
        qb.push(" AND role = ").push_bind(role);
    }
    if let Some(organizer_id) = query.organizer_id {
        qb.push(" AND organizer_id = ").push_bind(organizer_id);
    }
    qb.push(" ORDER BY created_at DESC LIMIT 200");
    let users = qb.build_query_as::<User>().fetch_all(&state.db).await?;
    Ok(Json(users))
}

async fn list_organizers(
    State(state): State<AppState>,
    CurrentUser(admin): CurrentUser,
) -> ApiResult<Json<Vec<Organizer>>> {
    require_admin(&admin)?;
    let organizers = sqlx::query_as::<_, Organizer>(
        "SELECT * FROM organizers ORDER BY is_system DESC, name ASC LIMIT 200",
    )
    .fetch_all(&state.db)
    .await?;
    Ok(Json(organizers))
}

#[derive(Debug, Deserialize)]
struct CreateOrganizerRequest {
    name: String,
    certification_number: Option<String>,
    support_email: Option<String>,
    support_phone: Option<String>,
}

async fn create_organizer(
    State(state): State<AppState>,
    CurrentUser(admin): CurrentUser,
    ApiJson(request): ApiJson<CreateOrganizerRequest>,
) -> ApiResult<(StatusCode, Json<Organizer>)> {
    require_admin(&admin)?;
    let name = request.name.trim();
    ensure_no_nul(name, "name")?;
    if name.is_empty() || name.chars().count() > 200 {
        return Err(AppError::validation(
            "name must be between 1 and 200 characters",
        ));
    }
    for (value, field) in [
        (
            request.certification_number.as_deref(),
            "certification_number",
        ),
        (request.support_email.as_deref(), "support_email"),
        (request.support_phone.as_deref(), "support_phone"),
    ] {
        if let Some(value) = value {
            ensure_no_nul(value, field)?;
        }
    }
    let certification_number = trim_optional(request.certification_number.as_deref());
    let support_email = trim_optional(request.support_email.as_deref());
    let support_phone = trim_optional(request.support_phone.as_deref());
    if let Some(email) = &support_email
        && (!email.contains('@') || email.chars().count() > 320)
    {
        return Err(AppError::validation("support_email is not valid"));
    }
    if let Some(phone) = &support_phone
        && phone.chars().count() > 40
    {
        return Err(AppError::validation(
            "support_phone must be at most 40 characters",
        ));
    }
    if let Some(certification) = &certification_number
        && certification.chars().count() > 100
    {
        return Err(AppError::validation(
            "certification_number must be at most 100 characters",
        ));
    }

    let organizer = sqlx::query_as::<_, Organizer>(
        r#"
        INSERT INTO organizers (name, certification_number, support_email, support_phone)
        VALUES ($1, $2, $3, $4)
        RETURNING *
        "#,
    )
    .bind(name)
    .bind(certification_number)
    .bind(support_email)
    .bind(support_phone)
    .fetch_one(&state.db)
    .await?;
    Ok((StatusCode::CREATED, Json(organizer)))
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
        Json(json!({ "status": "started", "source": "seoul_api" })),
    ))
}

async fn trigger_weather_refresh(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    require_admin(&user)?;
    let state = state.clone();
    tokio::spawn(async move {
        match weather::refresh_due(&state).await {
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
    organizers: i64,
    published_events: i64,
    active_tickets: i64,
    attended_tickets: i64,
    interests: i64,
    unread_notifications: i64,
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
            (SELECT COUNT(*) FROM organizers) AS organizers,
            (SELECT COUNT(*) FROM events WHERE status IN ('published', 'postponed')) AS published_events,
            (SELECT COUNT(*) FROM tickets WHERE status = 'registered') AS active_tickets,
            (SELECT COUNT(*) FROM tickets WHERE status = 'attended') AS attended_tickets,
            (SELECT COUNT(*) FROM event_interests) AS interests,
            (SELECT COUNT(*) FROM notifications WHERE is_read = FALSE) AS unread_notifications
        "#,
    )
    .fetch_one(&state.db)
    .await?;

    Ok(Json(AdminStatsResponse {
        stats,
        server_time: Utc::now(),
    }))
}
