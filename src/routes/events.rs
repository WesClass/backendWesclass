use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiPath, ApiQuery};
use crate::models::{AccessType, Event, EventStatus, Page};
use crate::routes::helpers::{
    EVENT_SELECT, ensure_max_len, ensure_no_nul, escape_like, fetch_event, offset, pagination,
    parse_filter_datetime,
};
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/events", get(list_events))
        .route("/events/{id}", get(get_event))
        .route("/events/{id}/weather", get(get_event_weather))
        .route("/events/{id}/poster", get(get_event_poster))
        .route(
            "/events/{id}/interest",
            post(add_interest).delete(remove_interest),
        )
        .route("/meta/filters", get(get_filters))
}

#[derive(Debug, Deserialize)]
pub struct EventListQuery {
    pub q: Option<String>,
    pub district: Option<String>,
    pub category: Option<String>,
    pub access_type: Option<AccessType>,
    pub is_outdoor: Option<bool>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub sort: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

async fn list_events(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<EventListQuery>,
) -> ApiResult<Json<Page<Event>>> {
    let (page, per_page) = pagination(query.page, query.per_page);
    if let Some(q) = query.q.as_deref() {
        ensure_no_nul(q, "q")?;
    }
    if let Some(district) = query.district.as_deref() {
        ensure_no_nul(district, "district")?;
    }
    if let Some(category) = query.category.as_deref() {
        ensure_no_nul(category, "category")?;
    }
    ensure_max_len(query.q.as_deref(), "q", 200)?;
    ensure_max_len(query.district.as_deref(), "district", 80)?;
    ensure_max_len(query.category.as_deref(), "category", 80)?;
    let from = query
        .from
        .as_deref()
        .map(|value| parse_filter_datetime(value, false))
        .transpose()?;
    let to = query
        .to
        .as_deref()
        .map(|value| parse_filter_datetime(value, true))
        .transpose()?;
    if let (Some(from), Some(to)) = (from, to)
        && from > to
    {
        return Err(AppError::validation("`from` must be before `to`"));
    }

    let sort = query.sort.as_deref().unwrap_or("soonest");
    if !matches!(sort, "soonest" | "popular" | "newest") {
        return Err(AppError::validation(
            "`sort` must be one of: soonest, popular, newest",
        ));
    }

    let mut count_qb = QueryBuilder::<Postgres>::new("SELECT COUNT(*) FROM events e");
    push_filters(&mut count_qb, &query, from, to);
    let total: i64 = count_qb.build_query_scalar().fetch_one(&state.db).await?;

    let mut qb = QueryBuilder::<Postgres>::new(EVENT_SELECT);
    push_filters(&mut qb, &query, from, to);
    match sort {
        "popular" => {
            qb.push(" ORDER BY interested_count DESC, e.start_time ASC, e.id ASC");
        }
        "newest" => {
            qb.push(" ORDER BY e.created_at DESC, e.id DESC");
        }
        _ => {
            // Ongoing multi-day exhibitions should appear near "now", before future events.
            qb.push(" ORDER BY GREATEST(e.start_time, now()) ASC, e.end_time ASC, e.id ASC");
        }
    }
    qb.push(" LIMIT ").push_bind(per_page);
    qb.push(" OFFSET ").push_bind(offset(page, per_page));

    let events = qb.build_query_as::<Event>().fetch_all(&state.db).await?;
    Ok(Json(Page::new(events, page, per_page, total)))
}

fn push_filters(
    qb: &mut QueryBuilder<'_, Postgres>,
    query: &EventListQuery,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
) {
    qb.push(" WHERE e.status IN ('published', 'postponed')");
    qb.push(" AND e.end_time >= ").push_bind(Utc::now());

    if let Some(q) = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        let pattern = format!("%{}%", escape_like(q));
        qb.push(" AND (e.title ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '\\' OR e.venue_name ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '\\' OR e.district ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '\\' OR e.description ILIKE ");
        qb.push_bind(pattern);
        qb.push(" ESCAPE '\\')");
    }
    if let Some(district) = query
        .district
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        qb.push(" AND e.district = ")
            .push_bind(district.to_string());
    }
    if let Some(category) = query
        .category
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        qb.push(" AND e.category = ANY(")
            .push_bind(category_values(category))
            .push(")");
    }
    if let Some(access_type) = query.access_type {
        qb.push(" AND e.access_type = ").push_bind(access_type);
    }
    if let Some(is_outdoor) = query.is_outdoor {
        qb.push(" AND e.is_outdoor = ").push_bind(is_outdoor);
    }
    if let Some(from) = from {
        qb.push(" AND e.end_time >= ").push_bind(from);
    }
    if let Some(to) = to {
        qb.push(" AND e.start_time <= ").push_bind(to);
    }
}

// The app filters by 4 vibe labels; Seoul events store Korean CODENAMEs and seeds use older names.
// shortcut: hardcoded Seoul CODENAME list, update it if Seoul adds new codes.
fn category_values(label: &str) -> Vec<String> {
    let values: &[&str] = match label {
        "Music" => &[
            "Music",
            "Concert",
            "콘서트",
            "클래식",
            "국악",
            "독주/독창회",
            "뮤지컬/오페라",
        ],
        "Art" => &["Art", "Exhibition", "전시/미술", "연극", "무용", "영화"],
        "Festival" => &[
            "Festival",
            "축제-기타",
            "축제-문화/예술",
            "축제-시민화합",
            "축제-전통/역사",
        ],
        "Outdoors" => &["Outdoors", "Sports", "축제-자연/경관", "축제-관광/체육"],
        _ => return vec![label.to_string()],
    };
    values.iter().map(|value| value.to_string()).collect()
}

async fn get_event(
    State(state): State<AppState>,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<Event>> {
    let event = fetch_event(&state.db, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    Ok(Json(event))
}

/// Uploaded cover image. Public like the event itself; the URL carries ?v= so it can be cached.
async fn get_event_poster(
    State(state): State<AppState>,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<impl axum::response::IntoResponse> {
    let (content_type, data): (String, Vec<u8>) =
        sqlx::query_as("SELECT content_type, data FROM event_posters WHERE event_id = $1")
            .bind(event_id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::not_found("Event has no uploaded poster"))?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, content_type),
            (
                axum::http::header::CACHE_CONTROL,
                "public, max-age=86400".to_string(),
            ),
            (
                axum::http::header::X_CONTENT_TYPE_OPTIONS,
                "nosniff".to_string(),
            ),
        ],
        data,
    ))
}

async fn get_event_weather(
    State(state): State<AppState>,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let event = fetch_event(&state.db, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;

    Ok(Json(json!({
        "event_id": event.id,
        "is_outdoor": event.is_outdoor,
        "rain_risk": event.rain_risk,
        "rain_probability": event.rain_probability,
        "precipitation_mm": event.precipitation_mm,
        "weather_checked_at": event.weather_checked_at,
    })))
}

async fn get_filters(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let districts: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT district FROM events
        WHERE status IN ('published', 'postponed') AND district IS NOT NULL AND district <> ''
        ORDER BY district
        "#,
    )
    .fetch_all(&state.db)
    .await?;
    let categories: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT category FROM events
        WHERE status IN ('published', 'postponed') AND category <> ''
        ORDER BY category
        "#,
    )
    .fetch_all(&state.db)
    .await?;

    Ok(Json(json!({
        "districts": districts,
        "categories": categories,
        "access_types": ["free_open", "free_booking", "paid"],
        "sorts": ["soonest", "popular", "newest"],
    })))
}

async fn add_interest(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let event = fetch_event(&state.db, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    if event.status != EventStatus::Published {
        return Err(AppError::conflict("This event is not open for interest"));
    }

    sqlx::query(
        r#"
        INSERT INTO event_interests (user_id, event_id)
        VALUES ($1, $2)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(user.id)
    .bind(event.id)
    .execute(&state.db)
    .await?;

    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM event_interests WHERE event_id = $1")
        .bind(event.id)
        .fetch_one(&state.db)
        .await?;

    Ok(Json(json!({
        "event_id": event.id,
        "interested": true,
        "interested_count": count,
    })))
}

async fn remove_interest(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    sqlx::query("DELETE FROM event_interests WHERE event_id = $1 AND user_id = $2")
        .bind(event_id)
        .bind(user.id)
        .execute(&state.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::category_values;

    #[test]
    fn vibe_labels_cover_stored_categories() {
        assert!(category_values("Music").contains(&"콘서트".to_string()));
        assert!(category_values("Outdoors").contains(&"Sports".to_string()));
        assert_eq!(category_values("Workshop"), vec!["Workshop".to_string()]);
    }
}
