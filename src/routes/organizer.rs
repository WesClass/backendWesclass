use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::models::{
    AttendeeRow, BookingStatus, Event, EventResponse, EventStatus, GateAssignment,
    OrganizerProfile, Page, User, UserRole,
};
use crate::routes::helpers::{
    active_booking_count, fetch_event_with_stats, fetch_event_with_stats_tx, fetch_organizer,
    fetch_weather, load_owned_event, load_owned_event_for_update, offset, pagination,
    trim_optional, trim_required,
};
use crate::services::notifications;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/organizer/profile", put(upsert_profile))
        .route("/organizer/events", get(list_events).post(create_event))
        .route("/organizer/events/{id}", get(get_event).patch(update_event))
        .route("/organizer/events/{id}/publish", post(publish_event))
        .route("/organizer/events/{id}/cancel", post(cancel_event))
        .route("/organizer/events/{id}/attendees", get(list_attendees))
        .route("/organizer/events/{id}/handlers", post(assign_handler))
        .route(
            "/organizer/events/{id}/handlers/{handler_id}",
            delete(remove_handler),
        )
}

fn require_organizer(user: &User) -> ApiResult<()> {
    if matches!(user.role, UserRole::Organizer | UserRole::Admin) {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "Only event organizers can perform this action",
        ))
    }
}

#[derive(Debug, Deserialize)]
struct ProfileRequest {
    organization_name: String,
    contact_email: Option<String>,
    description: Option<String>,
}

async fn upsert_profile(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<ProfileRequest>,
) -> ApiResult<Json<OrganizerProfile>> {
    require_organizer(&user)?;
    let organization_name = trim_required(&request.organization_name, "organization_name", 200)?;
    let contact_email = trim_optional(request.contact_email.as_deref());
    if let Some(email) = &contact_email
        && (!email.contains('@') || email.chars().count() > 320)
    {
        return Err(AppError::validation("contact_email is not valid"));
    }
    let description = trim_optional(request.description.as_deref());
    if let Some(description) = &description
        && description.chars().count() > 2_000
    {
        return Err(AppError::validation(
            "description must be at most 2000 characters",
        ));
    }

    let profile = sqlx::query_as::<_, OrganizerProfile>(
        r#"
        INSERT INTO organizer_profiles (user_id, organization_name, contact_email, description)
        VALUES ($1, $2, $3, $4)
        ON CONFLICT (user_id) DO UPDATE SET
            organization_name = EXCLUDED.organization_name,
            contact_email = EXCLUDED.contact_email,
            description = EXCLUDED.description,
            updated_at = now()
        RETURNING *
        "#,
    )
    .bind(user.id)
    .bind(organization_name)
    .bind(contact_email)
    .bind(description)
    .fetch_one(&state.db)
    .await?;

    Ok(Json(profile))
}

#[derive(Debug, Deserialize)]
struct EventInput {
    title: String,
    description: Option<String>,
    category: Option<String>,
    venue_name: String,
    address: String,
    district: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    starts_at: DateTime<Utc>,
    ends_at: Option<DateTime<Utc>>,
    is_free: Option<bool>,
    price_krw: Option<i32>,
    capacity: Option<i32>,
    image_url: Option<String>,
    source_url: Option<String>,
}

struct ValidatedEvent {
    title: String,
    description: String,
    category: String,
    venue_name: String,
    address: String,
    district: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    starts_at: DateTime<Utc>,
    ends_at: Option<DateTime<Utc>>,
    is_free: bool,
    price_krw: i32,
    capacity: Option<i32>,
    image_url: Option<String>,
    source_url: Option<String>,
}

fn validate_event(input: EventInput) -> ApiResult<ValidatedEvent> {
    let title = trim_required(&input.title, "title", 200)?;
    let description = input
        .description
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if description.chars().count() > 5_000 {
        return Err(AppError::validation(
            "description must be at most 5000 characters",
        ));
    }
    let category = trim_optional(input.category.as_deref()).unwrap_or_else(|| "other".into());
    if category.chars().count() > 80 {
        return Err(AppError::validation("category is too long"));
    }
    let venue_name = trim_required(&input.venue_name, "venue_name", 200)?;
    let address = trim_required(&input.address, "address", 300)?;
    let district = trim_optional(input.district.as_deref());
    if let Some(district) = &district
        && district.chars().count() > 80
    {
        return Err(AppError::validation("district is too long"));
    }

    let (latitude, longitude) = match (input.latitude, input.longitude) {
        (Some(lat), Some(lon))
            if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) =>
        {
            (Some(lat), Some(lon))
        }
        (None, None) => (None, None),
        _ => {
            return Err(AppError::validation(
                "latitude and longitude must both be valid coordinates",
            ));
        }
    };

    if input.starts_at < Utc::now() - Duration::minutes(5) {
        return Err(AppError::validation("starts_at must be in the future"));
    }
    if let Some(ends_at) = input.ends_at
        && ends_at <= input.starts_at
    {
        return Err(AppError::validation("ends_at must be after starts_at"));
    }

    let price_krw = input.price_krw.unwrap_or(0);
    if price_krw < 0 {
        return Err(AppError::validation("price_krw cannot be negative"));
    }
    let is_free = input.is_free.unwrap_or(price_krw == 0);
    if is_free && price_krw > 0 {
        return Err(AppError::validation(
            "free events cannot have a price above zero",
        ));
    }
    if !is_free && price_krw == 0 {
        return Err(AppError::validation(
            "paid events must have price_krw greater than zero",
        ));
    }

    if let Some(capacity) = input.capacity
        && capacity <= 0
    {
        return Err(AppError::validation("capacity must be greater than zero"));
    }

    let image_url = trim_optional(input.image_url.as_deref());
    let source_url = trim_optional(input.source_url.as_deref());
    validate_url(image_url.as_deref(), "image_url")?;
    validate_url(source_url.as_deref(), "source_url")?;

    Ok(ValidatedEvent {
        title,
        description,
        category,
        venue_name,
        address,
        district,
        latitude,
        longitude,
        starts_at: input.starts_at,
        ends_at: input.ends_at,
        is_free,
        price_krw,
        capacity: input.capacity,
        image_url,
        source_url,
    })
}

fn validate_url(value: Option<&str>, field: &str) -> ApiResult<()> {
    if let Some(value) = value {
        if value.chars().count() > 2_000 {
            return Err(AppError::validation(format!("{field} is too long")));
        }
        if !(value.starts_with("http://") || value.starts_with("https://")) {
            return Err(AppError::validation(format!(
                "{field} must be an http(s) URL"
            )));
        }
    }
    Ok(())
}

async fn create_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(input): ApiJson<EventInput>,
) -> ApiResult<(StatusCode, Json<EventResponse>)> {
    require_organizer(&user)?;
    let event = validate_event(input)?;

    let mut tx = state.db.begin().await?;
    sqlx::query(
        r#"
        INSERT INTO organizer_profiles (user_id, organization_name)
        VALUES ($1, $2)
        ON CONFLICT (user_id) DO NOTHING
        "#,
    )
    .bind(user.id)
    .bind(&user.display_name)
    .execute(&mut *tx)
    .await?;

    let created = sqlx::query_as::<_, Event>(
        r#"
        INSERT INTO events (
            external_source, organizer_id, title, description, category,
            venue_name, address, district, latitude, longitude,
            starts_at, ends_at, is_free, price_krw, capacity, image_url, source_url, status
        )
        VALUES (
            'organizer', $1, $2, $3, $4,
            $5, $6, $7, $8, $9,
            $10, $11, $12, $13, $14, $15, $16, 'draft'
        )
        RETURNING *
        "#,
    )
    .bind(user.id)
    .bind(&event.title)
    .bind(&event.description)
    .bind(&event.category)
    .bind(&event.venue_name)
    .bind(&event.address)
    .bind(&event.district)
    .bind(event.latitude)
    .bind(event.longitude)
    .bind(event.starts_at)
    .bind(event.ends_at)
    .bind(event.is_free)
    .bind(event.price_krw)
    .bind(event.capacity)
    .bind(&event.image_url)
    .bind(&event.source_url)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(EventResponse::from_event(created, None, None)),
    ))
}

#[derive(Debug, Deserialize)]
struct OrganizerEventQuery {
    status: Option<EventStatus>,
    page: Option<i64>,
    per_page: Option<i64>,
}

async fn list_events(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiQuery(query): ApiQuery<OrganizerEventQuery>,
) -> ApiResult<Json<Page<EventResponse>>> {
    require_organizer(&user)?;
    let (page, per_page) = pagination(query.page, query.per_page);

    let mut count_qb =
        QueryBuilder::<Postgres>::new("SELECT COUNT(*) FROM events e WHERE e.organizer_id = ");
    count_qb.push_bind(user.id);
    if let Some(status) = query.status {
        count_qb.push(" AND e.status = ").push_bind(status);
    }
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
        WHERE e.organizer_id = 
        "#;
    let mut qb = QueryBuilder::<Postgres>::new(sql);
    qb.push_bind(user.id);
    if let Some(status) = query.status {
        qb.push(" AND e.status = ").push_bind(status);
    }
    qb.push(" ORDER BY e.created_at DESC LIMIT ")
        .push_bind(per_page);
    qb.push(" OFFSET ").push_bind(offset(page, per_page));

    let events = qb.build_query_as::<Event>().fetch_all(&state.db).await?;
    let data = events
        .into_iter()
        .map(|event| EventResponse::from_event(event, None, None))
        .collect();
    Ok(Json(Page::new(data, page, per_page, total)))
}

async fn get_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<EventResponse>> {
    require_organizer(&user)?;
    let owned = load_owned_event(&state.db, &user, event_id).await?;
    let event = fetch_event_with_stats(&state.db, owned.id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    let organizer = match event.organizer_id {
        Some(organizer_id) => fetch_organizer(&state.db, organizer_id).await?,
        None => None,
    };
    let weather = fetch_weather(&state.db, event.id).await?;
    Ok(Json(EventResponse::from_event(event, organizer, weather)))
}

#[derive(Debug, Deserialize)]
struct EventUpdate {
    title: Option<String>,
    description: Option<String>,
    category: Option<String>,
    venue_name: Option<String>,
    address: Option<String>,
    district: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    starts_at: Option<DateTime<Utc>>,
    ends_at: Option<DateTime<Utc>>,
    is_free: Option<bool>,
    price_krw: Option<i32>,
    capacity: Option<i32>,
    image_url: Option<String>,
    source_url: Option<String>,
}

async fn update_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<EventUpdate>,
) -> ApiResult<Json<EventResponse>> {
    require_organizer(&user)?;
    let mut tx = state.db.begin().await?;
    let event = load_owned_event_for_update(&mut tx, &user, event_id).await?;
    if event.status == EventStatus::Cancelled {
        return Err(AppError::conflict("Cancelled events cannot be edited"));
    }

    // Validate each field only when supplied.
    let title = input
        .title
        .as_deref()
        .map(|value| trim_required(value, "title", 200))
        .transpose()?;
    let description = input.description.as_deref().map(str::trim).map(|value| {
        if value.chars().count() > 5_000 {
            Err(AppError::validation(
                "description must be at most 5000 characters",
            ))
        } else {
            Ok(value.to_string())
        }
    });
    let description = description.transpose()?;
    let category = input
        .category
        .as_deref()
        .map(|value| trim_optional(Some(value)))
        .map(|value| value.unwrap_or_else(|| "other".into()));
    if let Some(category) = &category
        && category.chars().count() > 80
    {
        return Err(AppError::validation("category is too long"));
    }
    let venue_name = input
        .venue_name
        .as_deref()
        .map(|value| trim_required(value, "venue_name", 200))
        .transpose()?;
    let address = input
        .address
        .as_deref()
        .map(|value| trim_required(value, "address", 300))
        .transpose()?;
    let district = input
        .district
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    if let Some(Some(district)) = &district
        && district.chars().count() > 80
    {
        return Err(AppError::validation("district is too long"));
    }

    let coordinates_supplied = input.latitude.is_some() || input.longitude.is_some();
    if coordinates_supplied {
        match (input.latitude, input.longitude) {
            (Some(lat), Some(lon))
                if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) => {}
            _ => {
                return Err(AppError::validation(
                    "latitude and longitude must both be valid coordinates",
                ));
            }
        }
    }

    let starts_at = input.starts_at.unwrap_or(event.starts_at);
    let ends_at = input.ends_at.or(event.ends_at);
    if input.starts_at.is_some() && starts_at < Utc::now() - Duration::minutes(5) {
        return Err(AppError::validation("starts_at must be in the future"));
    }
    if let Some(ends_at) = ends_at
        && ends_at <= starts_at
    {
        return Err(AppError::validation("ends_at must be after starts_at"));
    }

    let price_krw = input.price_krw.unwrap_or(event.price_krw);
    let is_free = input.is_free.unwrap_or(event.is_free);
    if price_krw < 0 {
        return Err(AppError::validation("price_krw cannot be negative"));
    }
    if is_free && price_krw > 0 {
        return Err(AppError::validation(
            "free events cannot have a price above zero",
        ));
    }
    if !is_free && price_krw == 0 {
        return Err(AppError::validation(
            "paid events must have price_krw greater than zero",
        ));
    }
    if let Some(capacity) = input.capacity {
        if capacity <= 0 {
            return Err(AppError::validation("capacity must be greater than zero"));
        }
        let booked = active_booking_count(&mut tx, event.id).await?;
        if (capacity as i64) < booked {
            return Err(AppError::conflict(
                "capacity cannot be lower than the number of active bookings",
            ));
        }
    }

    let image_url = input
        .image_url
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    let source_url = input
        .source_url
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    if let Some(Some(url)) = &image_url {
        validate_url(Some(url), "image_url")?;
    }
    if let Some(Some(url)) = &source_url {
        validate_url(Some(url), "source_url")?;
    }

    let notify_attendees = event.status == EventStatus::Published
        && (input.starts_at.is_some()
            || input.ends_at.is_some()
            || input.venue_name.is_some()
            || input.address.is_some()
            || input.title.is_some());

    let mut qb = QueryBuilder::<Postgres>::new("UPDATE events SET updated_at = now()");
    if let Some(value) = &title {
        qb.push(", title = ").push_bind(value.clone());
    }
    if let Some(value) = &description {
        qb.push(", description = ").push_bind(value.clone());
    }
    if let Some(value) = &category {
        qb.push(", category = ").push_bind(value.clone());
    }
    if let Some(value) = &venue_name {
        qb.push(", venue_name = ").push_bind(value.clone());
    }
    if let Some(value) = &address {
        qb.push(", address = ").push_bind(value.clone());
    }
    if let Some(value) = &district {
        qb.push(", district = ").push_bind(value.clone());
    }
    if let Some(value) = input.latitude {
        qb.push(", latitude = ").push_bind(value);
    }
    if let Some(value) = input.longitude {
        qb.push(", longitude = ").push_bind(value);
    }
    if input.starts_at.is_some() {
        qb.push(", starts_at = ").push_bind(starts_at);
    }
    if input.ends_at.is_some() {
        qb.push(", ends_at = ").push_bind(ends_at);
    }
    if input.is_free.is_some() {
        qb.push(", is_free = ").push_bind(is_free);
    }
    if input.price_krw.is_some() {
        qb.push(", price_krw = ").push_bind(price_krw);
    }
    if let Some(capacity) = input.capacity {
        qb.push(", capacity = ").push_bind(capacity);
    }
    if let Some(value) = &image_url {
        qb.push(", image_url = ").push_bind(value.clone());
    }
    if let Some(value) = &source_url {
        qb.push(", source_url = ").push_bind(value.clone());
    }
    qb.push(" WHERE id = ").push_bind(event.id);
    qb.push(" RETURNING *");

    let updated = qb.build_query_as::<Event>().fetch_one(&mut *tx).await?;
    if notify_attendees {
        notifications::enqueue_event_updated(&mut tx, &updated).await?;
    }
    let enriched = fetch_event_with_stats_tx(&mut tx, updated.id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    tx.commit().await?;

    Ok(Json(EventResponse::from_event(enriched, None, None)))
}

async fn publish_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<EventResponse>> {
    require_organizer(&user)?;
    let mut tx = state.db.begin().await?;
    let event = load_owned_event_for_update(&mut tx, &user, event_id).await?;

    if event.status == EventStatus::Cancelled {
        return Err(AppError::conflict("Cancelled events cannot be published"));
    }
    if event.status == EventStatus::Completed {
        return Err(AppError::conflict("Completed events cannot be published"));
    }
    if event.status == EventStatus::Published {
        let enriched = fetch_event_with_stats_tx(&mut tx, event.id)
            .await?
            .ok_or_else(|| AppError::not_found("Event not found"))?;
        tx.commit().await?;
        return Ok(Json(EventResponse::from_event(enriched, None, None)));
    }

    if event.title.trim().is_empty() || event.venue_name.trim().is_empty() {
        return Err(AppError::validation(
            "title and venue_name are required before publishing",
        ));
    }
    if event.starts_at <= Utc::now() {
        return Err(AppError::validation(
            "starts_at must be in the future before publishing",
        ));
    }
    if let Some(capacity) = event.capacity {
        let booked = active_booking_count(&mut tx, event.id).await?;
        if booked > capacity as i64 {
            return Err(AppError::conflict(
                "capacity is lower than the number of active bookings",
            ));
        }
    }

    sqlx::query("UPDATE events SET status = 'published', updated_at = now() WHERE id = $1")
        .bind(event.id)
        .execute(&mut *tx)
        .await?;
    let enriched = fetch_event_with_stats_tx(&mut tx, event.id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    tx.commit().await?;

    Ok(Json(EventResponse::from_event(enriched, None, None)))
}

#[derive(Debug, Deserialize)]
struct CancelRequest {
    reason: Option<String>,
}

async fn cancel_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<CancelRequest>,
) -> ApiResult<Json<EventResponse>> {
    require_organizer(&user)?;
    let mut tx = state.db.begin().await?;
    let event = load_owned_event_for_update(&mut tx, &user, event_id).await?;

    if event.status == EventStatus::Completed {
        return Err(AppError::conflict("Completed events cannot be cancelled"));
    }
    if event.status == EventStatus::Cancelled {
        let enriched = fetch_event_with_stats_tx(&mut tx, event.id)
            .await?
            .ok_or_else(|| AppError::not_found("Event not found"))?;
        tx.commit().await?;
        return Ok(Json(EventResponse::from_event(enriched, None, None)));
    }

    let reason = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("Cancelled by organizer")
        .to_string();
    if reason.chars().count() > 500 {
        return Err(AppError::validation(
            "reason must be at most 500 characters",
        ));
    }

    sqlx::query(
        r#"
        UPDATE events
        SET status = 'cancelled', cancellation_reason = $2, updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(event.id)
    .bind(&reason)
    .execute(&mut *tx)
    .await?;
    let notified = notifications::enqueue_event_cancelled(&mut tx, &event, &reason).await?;
    tracing::info!(event_id = %event.id, notified, "event cancelled and attendees notified");

    let enriched = fetch_event_with_stats_tx(&mut tx, event.id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    tx.commit().await?;

    Ok(Json(EventResponse::from_event(enriched, None, None)))
}

#[derive(Debug, Deserialize)]
struct AttendeeQuery {
    status: Option<BookingStatus>,
    page: Option<i64>,
    per_page: Option<i64>,
}

async fn list_attendees(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<AttendeeQuery>,
) -> ApiResult<Json<Page<AttendeeRow>>> {
    require_organizer(&user)?;
    let event = load_owned_event(&state.db, &user, event_id).await?;
    let (page, per_page) = pagination(query.page, query.per_page);

    let total: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM bookings b
        WHERE b.event_id = $1 AND ($2::booking_status IS NULL OR b.status = $2)
        "#,
    )
    .bind(event.id)
    .bind(query.status)
    .fetch_one(&state.db)
    .await?;

    let rows = sqlx::query_as::<_, AttendeeRow>(
        r#"
        SELECT
            b.id AS booking_id,
            b.status AS booking_status,
            b.payment_status,
            b.booked_at,
            u.id AS user_id,
            u.display_name,
            u.email,
            t.id AS ticket_id,
            t.status AS ticket_status,
            t.checked_in_at
        FROM bookings b
        JOIN users u ON u.id = b.user_id
        LEFT JOIN tickets t ON t.booking_id = b.id
        WHERE b.event_id = $1 AND ($2::booking_status IS NULL OR b.status = $2)
        ORDER BY b.booked_at DESC
        LIMIT $3 OFFSET $4
        "#,
    )
    .bind(event.id)
    .bind(query.status)
    .bind(per_page)
    .bind(offset(page, per_page))
    .fetch_all(&state.db)
    .await?;

    Ok(Json(Page::new(rows, page, per_page, total)))
}

#[derive(Debug, Deserialize)]
struct AssignHandlerRequest {
    email: String,
    gate_id: Option<String>,
}

async fn assign_handler(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<AssignHandlerRequest>,
) -> ApiResult<(StatusCode, Json<GateAssignment>)> {
    require_organizer(&user)?;
    load_owned_event(&state.db, &user, event_id).await?;

    let email = request.email.trim().to_ascii_lowercase();
    if !email.contains('@') {
        return Err(AppError::validation("A valid handler email is required"));
    }
    let gate_id = request
        .gate_id
        .as_deref()
        .map(str::trim)
        .filter(|gate| !gate.is_empty())
        .unwrap_or("gate-1");
    if gate_id.chars().count() > 64 {
        return Err(AppError::validation("gate_id is too long"));
    }

    let handler = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| {
            AppError::not_found("Handler account not found; ask them to sign in first")
        })?;
    if !matches!(handler.role, UserRole::Handler | UserRole::Admin) {
        return Err(AppError::conflict(
            "The user must have the handler role before being assigned to a gate",
        ));
    }

    sqlx::query(
        r#"
        INSERT INTO gate_assignments (event_id, handler_id, gate_id)
        VALUES ($1, $2, $3)
        ON CONFLICT (event_id, handler_id, gate_id) DO NOTHING
        "#,
    )
    .bind(event_id)
    .bind(handler.id)
    .bind(gate_id)
    .execute(&state.db)
    .await?;

    let assignment = sqlx::query_as::<_, GateAssignment>(
        r#"
        SELECT * FROM gate_assignments
        WHERE event_id = $1 AND handler_id = $2 AND gate_id = $3
        "#,
    )
    .bind(event_id)
    .bind(handler.id)
    .bind(gate_id)
    .fetch_one(&state.db)
    .await?;

    Ok((StatusCode::CREATED, Json(assignment)))
}

async fn remove_handler(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath((event_id, handler_id)): ApiPath<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    require_organizer(&user)?;
    load_owned_event(&state.db, &user, event_id).await?;
    let result =
        sqlx::query("DELETE FROM gate_assignments WHERE event_id = $1 AND handler_id = $2")
            .bind(event_id)
            .bind(handler_id)
            .execute(&state.db)
            .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::not_found("Handler assignment not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}
