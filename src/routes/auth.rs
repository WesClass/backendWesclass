use axum::Json;
use axum::extract::State;
use axum::routing::post;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{ApiResult, AppError};
use crate::extract::ApiJson;
use crate::models::{User, UserRole};
use crate::routes::helpers::ensure_no_nul;
use crate::state::AppState;

const DEV_ORGANIZER_NAME: &str = "WesClass Dev Organizer";

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/auth/firebase", post(exchange_firebase))
        .route("/auth/sync", post(exchange_firebase))
        .route("/auth/dev", post(dev_login))
}

#[derive(Debug, Deserialize)]
struct FirebaseLoginRequest {
    id_token: String,
}

#[derive(Debug, Deserialize)]
struct DevLoginRequest {
    email: String,
    #[serde(alias = "display_name")]
    name: Option<String>,
    role: Option<UserRole>,
    organizer_id: Option<Uuid>,
}

#[derive(Debug, Serialize)]
struct LoginResponse {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    user: User,
}

async fn exchange_firebase(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<FirebaseLoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    let identity = state.firebase.verify(request.id_token.trim()).await?;
    ensure_no_nul(&identity.email, "email")?;
    ensure_no_nul(&identity.display_name, "name")?;

    let existing_by_uid = sqlx::query_as::<_, User>("SELECT * FROM users WHERE firebase_uid = $1")
        .bind(&identity.uid)
        .fetch_optional(&state.db)
        .await?;

    let user = if let Some(existing) = existing_by_uid {
        // Name and photo are user-owned once the account exists (PATCH /me); only the
        // first sign-in seeds them from the Firebase token, so re-login never reverts edits.
        sqlx::query_as::<_, User>(
            r#"
            UPDATE users
            SET email = $2,
                last_login_at = now(),
                is_active = TRUE,
                role = CASE
                    WHEN role = 'attendee' AND $2 = ANY($3::text[]) THEN 'admin'
                    ELSE role
                END,
                organizer_id = CASE
                    WHEN role = 'attendee' AND $2 = ANY($3::text[]) THEN NULL
                    ELSE organizer_id
                END,
                updated_at = now()
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(existing.id)
        .bind(&identity.email)
        .bind(&state.config.admin_emails)
        .fetch_one(&state.db)
        .await?
    } else if let Some(existing) = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1")
        .bind(&identity.email)
        .fetch_optional(&state.db)
        .await?
    {
        // Only demo/seed rows with placeholder UIDs may be adopted. A real account
        // already linked to another Firebase UID must not be taken over by email match.
        if !existing.firebase_uid.starts_with("dev-") {
            return Err(AppError::conflict(
                "This email is already linked to another Firebase account",
            ));
        }

        sqlx::query_as::<_, User>(
            r#"
            UPDATE users
            SET firebase_uid = $2,
                name = $3,
                photo_url = COALESCE($4, photo_url),
                last_login_at = now(),
                is_active = TRUE,
                role = CASE
                    WHEN role = 'attendee' AND users.email = ANY($5::text[]) THEN 'admin'
                    ELSE role
                END,
                organizer_id = CASE
                    WHEN role = 'attendee' AND users.email = ANY($5::text[]) THEN NULL
                    ELSE organizer_id
                END,
                updated_at = now()
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(existing.id)
        .bind(&identity.uid)
        .bind(&identity.display_name)
        .bind(&identity.photo_url)
        .bind(&state.config.admin_emails)
        .fetch_one(&state.db)
        .await?
    } else {
        sqlx::query_as::<_, User>(
            r#"
            INSERT INTO users (firebase_uid, email, name, photo_url, role, last_login_at)
            VALUES (
                $1, $2, $3, $4,
                CASE WHEN $2 = ANY($5::text[]) THEN 'admin' ELSE 'attendee' END,
                now()
            )
            RETURNING *
            "#,
        )
        .bind(&identity.uid)
        .bind(&identity.email)
        .bind(&identity.display_name)
        .bind(&identity.photo_url)
        .bind(&state.config.admin_emails)
        .fetch_one(&state.db)
        .await?
    };

    login_response(&state, user)
}

async fn dev_login(
    State(state): State<AppState>,
    ApiJson(request): ApiJson<DevLoginRequest>,
) -> ApiResult<Json<LoginResponse>> {
    if !state.config.dev_auth_enabled {
        return Err(AppError::not_found("Dev authentication is disabled"));
    }

    let email = request.email.trim().to_ascii_lowercase();
    ensure_no_nul(&email, "email")?;
    if !email.contains('@') || email.len() > 320 {
        return Err(AppError::validation("A valid email is required"));
    }
    let role = request.role.unwrap_or(UserRole::Attendee);
    if role == UserRole::Admin && !state.config.admin_emails.contains(&email) {
        return Err(AppError::forbidden(
            "Admin role is restricted to configured ADMIN_EMAILS",
        ));
    }

    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            email
                .split('@')
                .next()
                .unwrap_or("SeoRoute User")
                .to_string()
        });
    ensure_no_nul(&name, "name")?;
    if name.chars().count() > 120 {
        return Err(AppError::validation("name must be at most 120 characters"));
    }

    let existing = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&state.db)
        .await?;

    let organizer_id = if matches!(role, UserRole::Organizer | UserRole::Ticketing) {
        match request.organizer_id {
            Some(organizer_id) => {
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
            None => match existing.as_ref().and_then(|user| user.organizer_id) {
                Some(organizer_id) => Some(organizer_id),
                None => Some(ensure_dev_organizer(&state).await?),
            },
        }
    } else {
        None
    };

    let user = match existing {
        Some(existing) => {
            sqlx::query_as::<_, User>(
                r#"
            UPDATE users
            SET name = $2,
                role = $3,
                organizer_id = $4,
                last_login_at = now(),
                is_active = TRUE,
                updated_at = now()
            WHERE id = $1
            RETURNING *
            "#,
            )
            .bind(existing.id)
            .bind(&name)
            .bind(role)
            .bind(organizer_id)
            .fetch_one(&state.db)
            .await?
        }
        None => {
            sqlx::query_as::<_, User>(
                r#"
            INSERT INTO users (firebase_uid, email, name, role, organizer_id, last_login_at)
            VALUES ($1, $2, $3, $4, $5, now())
            RETURNING *
            "#,
            )
            .bind(dev_uid(&email))
            .bind(&email)
            .bind(&name)
            .bind(role)
            .bind(organizer_id)
            .fetch_one(&state.db)
            .await?
        }
    };

    login_response(&state, user)
}

async fn ensure_dev_organizer(state: &AppState) -> ApiResult<Uuid> {
    sqlx::query_scalar(
        r#"
        INSERT INTO organizers (name, is_system)
        VALUES ($1, FALSE)
        ON CONFLICT (name) DO UPDATE SET updated_at = now()
        RETURNING id
        "#,
    )
    .bind(DEV_ORGANIZER_NAME)
    .fetch_one(&state.db)
    .await
    .map_err(Into::into)
}

fn dev_uid(email: &str) -> String {
    let digest = Sha256::digest(email.as_bytes());
    format!("dev-{}", hex::encode(&digest[..16]))
}

fn login_response(state: &AppState, user: User) -> ApiResult<Json<LoginResponse>> {
    let (access_token, expires_in) = state.jwt.issue(&user)?;
    Ok(Json(LoginResponse {
        access_token,
        token_type: "Bearer",
        expires_in,
        user,
    }))
}
