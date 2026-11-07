use axum::Json;
use axum::extract::State;
use axum::routing::post;
use serde::{Deserialize, Serialize};

use crate::error::{ApiResult, AppError};
use crate::extract::ApiJson;
use crate::models::{User, UserRole};
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/auth/firebase", post(exchange_firebase))
        .route("/auth/dev", post(dev_login))
}

#[derive(Debug, Deserialize)]
struct FirebaseLoginRequest {
    id_token: String,
}

#[derive(Debug, Deserialize)]
struct DevLoginRequest {
    email: String,
    display_name: Option<String>,
    role: Option<UserRole>,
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

    let user = sqlx::query_as::<_, User>(
        r#"
        INSERT INTO users (firebase_uid, email, display_name, photo_url, role)
        VALUES (
            $1, $2, $3, $4,
            CASE WHEN $2 = ANY($5::text[]) THEN 'admin'::user_role ELSE 'user'::user_role END
        )
        ON CONFLICT (email) DO UPDATE SET
            firebase_uid = COALESCE(users.firebase_uid, EXCLUDED.firebase_uid),
            display_name = EXCLUDED.display_name,
            photo_url = COALESCE(EXCLUDED.photo_url, users.photo_url),
            role = CASE
                WHEN users.role = 'user' AND users.email = ANY($5::text[])
                    THEN 'admin'::user_role
                ELSE users.role
            END,
            is_active = TRUE,
            updated_at = now()
        RETURNING *
        "#,
    )
    .bind(&identity.uid)
    .bind(&identity.email)
    .bind(&identity.display_name)
    .bind(&identity.photo_url)
    .bind(&state.config.admin_emails)
    .fetch_one(&state.db)
    .await?;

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
    if !email.contains('@') || email.len() > 320 {
        return Err(AppError::validation("A valid email is required"));
    }

    let role = request.role.unwrap_or(UserRole::User);
    if role == UserRole::Admin && !state.config.admin_emails.contains(&email) {
        return Err(AppError::forbidden(
            "Admin role is restricted to configured ADMIN_EMAILS",
        ));
    }

    let display_name = request
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            email
                .split('@')
                .next()
                .unwrap_or("WesClass User")
                .to_string()
        });
    if display_name.chars().count() > 120 {
        return Err(AppError::validation(
            "display_name must be at most 120 characters",
        ));
    }

    let user = sqlx::query_as::<_, User>(
        r#"
        INSERT INTO users (email, display_name, role)
        VALUES ($1, $2, $3)
        ON CONFLICT (email) DO UPDATE SET
            display_name = EXCLUDED.display_name,
            role = EXCLUDED.role,
            is_active = TRUE,
            updated_at = now()
        RETURNING *
        "#,
    )
    .bind(&email)
    .bind(&display_name)
    .bind(role)
    .fetch_one(&state.db)
    .await?;

    login_response(&state, user)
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
