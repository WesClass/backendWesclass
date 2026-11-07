use axum::Json;
use axum::extract::State;
use axum::routing::get;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Postgres, QueryBuilder};

use crate::error::{ApiResult, AppError};
use crate::extract::{ApiPath, ApiQuery};
use crate::models::{Event, EventResponse, EventStatus, Page};
use crate::routes::helpers::{
    escape_like, fetch_event_with_stats, fetch_organizer, fetch_weather, offset, pagination,
    parse_filter_datetime,
};
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/events", get(list_events))
        .route("/events/{id}", get(get_event))
        .route("/events/{id}/weather", get(get_event_weather))
        .route("/meta/filters", get(get_filters))
}

#[derive(Debug, Deserialize)]
pub struct EventListQuery {
    pub q: Option<String>,
    pub district: Option<String>,
    pub category: Option<String>,
    pub is_free: Option<bool>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub sort: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

async fn list_events(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<EventListQuery>,
) -> ApiResult<Json<Page<EventResponse>>> {
    let (page, per_page) = pagination(query.page, query.per_page);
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

    let sql = r#"
        SELECT e.*,
               COALESCE(b.booked_count, 0)::bigint AS booked_count,
               w.risk AS weather_risk
        FROM events e
        LEFT JOIN (
            SELECT event_id, COUNT(*) AS booked_count
            FROM bookings
            WHERE status <> 'cancelled'
            GROUP BY event_id
        ) b ON b.event_id = e.id
        LEFT JOIN weather_snapshots w ON w.event_id = e.id
        "#;
    let mut qb = QueryBuilder::<Postgres>::new(sql);
    push_filters(&mut qb, &query, from, to);
    match sort {
        "popular" => {
            qb.push(" ORDER BY COALESCE(b.booked_count, 0) DESC, e.starts_at ASC, e.id ASC");
        }
        "newest" => {
            qb.push(" ORDER BY e.created_at DESC, e.id DESC");
        }
        _ => {
            qb.push(" ORDER BY e.starts_at ASC, e.id ASC");
        }
    }
    qb.push(" LIMIT ").push_bind(per_page);
    qb.push(" OFFSET ").push_bind(offset(page, per_page));

    let events = qb.build_query_as::<Event>().fetch_all(&state.db).await?;
    let data = events
        .into_iter()
        .map(|event| EventResponse::from_event(event, None, None))
        .collect();

    Ok(Json(Page::new(data, page, per_page, total)))
}

fn push_filters(
    qb: &mut QueryBuilder<'_, Postgres>,
    query: &EventListQuery,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
) {
    let now = Utc::now();
    qb.push(" WHERE e.status = 'published'");
    qb.push(" AND COALESCE(e.ends_at, e.starts_at + interval '4 hours') >= ")
        .push_bind(now);

    if let Some(q) = query.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        let pattern = format!("%{}%", escape_like(q));
        qb.push(" AND (e.title ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '\\' OR e.venue_name ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '\\' OR e.address ILIKE ");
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
        qb.push(" AND e.category = ")
            .push_bind(category.to_string());
    }
    if let Some(is_free) = query.is_free {
        qb.push(" AND e.is_free = ").push_bind(is_free);
    }
    if let Some(from) = from {
        qb.push(" AND COALESCE(e.ends_at, e.starts_at) >= ")
            .push_bind(from);
    }
    if let Some(to) = to {
        qb.push(" AND e.starts_at <= ").push_bind(to);
    }
}

async fn get_event(
    State(state): State<AppState>,
    ApiPath(event_id): ApiPath<uuid::Uuid>,
) -> ApiResult<Json<EventResponse>> {
    let event = fetch_event_with_stats(&state.db, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    if event.status == EventStatus::Draft {
        return Err(AppError::not_found("Event not found"));
    }

    let organizer = match event.organizer_id {
        Some(user_id) => fetch_organizer(&state.db, user_id).await?,
        None => None,
    };
    let weather = fetch_weather(&state.db, event.id).await?;

    Ok(Json(EventResponse::from_event(event, organizer, weather)))
}

async fn get_event_weather(
    State(state): State<AppState>,
    ApiPath(event_id): ApiPath<uuid::Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let event =
        sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = $1 AND status <> 'draft'")
            .bind(event_id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::not_found("Event not found"))?;

    let weather = fetch_weather(&state.db, event.id).await?.ok_or_else(|| {
        AppError::not_found("No weather forecast is available for this event yet")
    })?;

    Ok(Json(json!({
        "event_id": event.id,
        "weather": weather,
    })))
}

async fn get_filters(State(state): State<AppState>) -> ApiResult<Json<serde_json::Value>> {
    let districts: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT district FROM events
        WHERE status = 'published' AND district IS NOT NULL AND district <> ''
        ORDER BY district
        "#,
    )
    .fetch_all(&state.db)
    .await?;
    let categories: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT category FROM events
        WHERE status = 'published' AND category <> ''
        ORDER BY category
        "#,
    )
    .fetch_all(&state.db)
    .await?;

    Ok(Json(json!({
        "districts": districts,
        "categories": categories,
        "sorts": ["soonest", "popular", "newest"],
    })))
}
