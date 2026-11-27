use axum::extract::FromRequestParts;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;

use crate::error::{ApiResult, AppError};
use crate::models::{User, UserRole};
use crate::state::AppState;

/// Authenticated user loaded fresh from PostgreSQL on every request.
/// Loading from the database means role changes and deactivations apply immediately.
#[derive(Debug, Clone)]
pub struct CurrentUser(pub User);

impl CurrentUser {
    pub fn is_admin(&self) -> bool {
        self.0.role == UserRole::Admin
    }

    pub fn is_organizer(&self) -> bool {
        matches!(self.0.role, UserRole::Organizer | UserRole::Admin)
    }

    pub fn is_ticketing(&self) -> bool {
        matches!(
            self.0.role,
            UserRole::Ticketing | UserRole::Organizer | UserRole::Admin
        )
    }

    pub fn organizer_id(&self) -> Option<uuid::Uuid> {
        self.0.organizer_id
    }

    pub fn require_any(&self, roles: &[UserRole]) -> ApiResult<()> {
        if self.is_admin() || roles.contains(&self.0.role) {
            return Ok(());
        }
        Err(AppError::forbidden(
            "Your account does not have permission to perform this action",
        ))
    }
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let header = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| AppError::unauthorized("Authentication is required"))?;

        let token = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("bearer "))
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| AppError::unauthorized("Authorization header must use Bearer auth"))?;

        let claims = state.jwt.decode(token)?;

        let user =
            sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1 AND is_active = TRUE")
                .bind(claims.sub)
                .fetch_optional(&state.db)
                .await?
                .ok_or_else(|| AppError::unauthorized("Account is not active"))?;

        Ok(Self(user))
    }
}
