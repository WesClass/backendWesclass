use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::models::{
    AccessType, AttendeeRow, Event, EventStatus, NotificationType, Organizer, Page, StaffRow,
    TicketStatus, User, UserRole,
};
use crate::routes::helpers::{
    EVENT_SELECT, load_owned_event, load_owned_event_for_update, offset, pagination,
    sniff_image_type, trim_optional, trim_required,
};
use crate::services::notifications;
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/organizer/profile", get(get_profile).put(upsert_profile))
        .route("/organizer/events", get(list_events).post(create_event))
        .route("/organizer/events/{id}", get(get_event).patch(update_event))
        .route("/organizer/events/{id}/poster", put(upload_poster))
        .route("/organizer/events/{id}/cancel", post(cancel_event))
        .route("/organizer/events/{id}/attendees", get(list_attendees))
        .route("/organizer/staff", get(list_staff).post(add_staff))
        .route("/organizer/staff/{user_id}", delete(remove_staff))
}

fn require_event_manager(user: &User) -> ApiResult<()> {
    if matches!(user.role, UserRole::Organizer | UserRole::Admin) {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "Only event organizers can access this resource",
        ))
    }
}

fn organizer_scope(user: &User) -> ApiResult<Uuid> {
    if user.role != UserRole::Organizer {
        return Err(AppError::forbidden(
            "Only organizer accounts can perform this action",
        ));
    }
    user.organizer_id
        .ok_or_else(|| AppError::forbidden("Organizer account is not linked to an organizer"))
}

// ---------------------------------------------------------------------------
// Organizer profile
// ---------------------------------------------------------------------------
async fn get_profile(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Organizer>> {
    let organizer_id = organizer_scope(&user)?;
    let organizer = sqlx::query_as::<_, Organizer>("SELECT * FROM organizers WHERE id = $1")
        .bind(organizer_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("Organizer not found"))?;
    Ok(Json(organizer))
}

#[derive(Debug, Deserialize)]
struct ProfileRequest {
    name: String,
    certification_number: Option<String>,
    support_email: Option<String>,
    support_phone: Option<String>,
}

async fn upsert_profile(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<ProfileRequest>,
) -> ApiResult<Json<Organizer>> {
    let organizer_id = organizer_scope(&user)?;
    let name = trim_required(&request.name, "name", 200)?;
    let certification_number = trim_optional(request.certification_number.as_deref());
    let support_email = trim_optional(request.support_email.as_deref());
    if let Some(email) = &support_email
        && (!email.contains('@') || email.chars().count() > 320)
    {
        return Err(AppError::validation("support_email is not valid"));
    }
    let support_phone = trim_optional(request.support_phone.as_deref());

    let organizer = sqlx::query_as::<_, Organizer>(
        r#"
        UPDATE organizers
        SET name = $2,
            certification_number = $3,
            support_email = $4,
            support_phone = $5,
            updated_at = now()
        WHERE id = $1
        RETURNING *
        "#,
    )
    .bind(organizer_id)
    .bind(name)
    .bind(certification_number)
    .bind(support_email)
    .bind(support_phone)
    .fetch_one(&state.db)
    .await?;
    Ok(Json(organizer))
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------
#[derive(Debug, Deserialize)]
struct EventInput {
    title: String,
    description: Option<String>,
    category: String,
    start_time: DateTime<Utc>,
    end_time: DateTime<Utc>,
    venue_name: String,
    district: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    is_outdoor: Option<bool>,
    access_type: AccessType,
    price: Option<i32>,
    capacity: Option<i32>,
    poster_url: Option<String>,
    homepage_url: Option<String>,
}

struct ValidatedEvent {
    title: String,
    description: Option<String>,
    category: String,
    start_time: DateTime<Utc>,
    end_time: DateTime<Utc>,
    venue_name: String,
    district: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    is_outdoor: bool,
    access_type: AccessType,
    price: i32,
    capacity: Option<i32>,
    remaining_capacity: Option<i32>,
    poster_url: Option<String>,
    homepage_url: Option<String>,
}

fn validate_event(input: EventInput) -> ApiResult<ValidatedEvent> {
    let title = trim_required(&input.title, "title", 200)?;
    let category = trim_required(&input.category, "category", 80)?;
    let venue_name = trim_required(&input.venue_name, "venue_name", 200)?;
    let description = trim_optional(input.description.as_deref());
    if let Some(description) = &description
        && description.chars().count() > 5_000
    {
        return Err(AppError::validation(
            "description must be at most 5000 characters",
        ));
    }
    let district = trim_optional(input.district.as_deref());
    if let Some(district) = &district
        && district.chars().count() > 80
    {
        return Err(AppError::validation("district is too long"));
    }

    if input.end_time < input.start_time {
        return Err(AppError::validation("end_time must be after start_time"));
    }
    if input.end_time < Utc::now() {
        return Err(AppError::validation("end_time must be in the future"));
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

    let price = input.price.unwrap_or(0);
    if price < 0 {
        return Err(AppError::validation("price cannot be negative"));
    }
    let capacity = input.capacity;
    let (price, capacity, remaining_capacity) = match input.access_type {
        AccessType::FreeOpen => {
            if capacity.is_some() || price != 0 {
                return Err(AppError::validation(
                    "free_open events cannot have capacity or price",
                ));
            }
            (0, None, None)
        }
        AccessType::FreeBooking => {
            let capacity = capacity.unwrap_or(0);
            if capacity <= 0 {
                return Err(AppError::validation(
                    "free_booking events require capacity > 0",
                ));
            }
            if price != 0 {
                return Err(AppError::validation(
                    "free_booking events must have price = 0",
                ));
            }
            (0, Some(capacity), Some(capacity))
        }
        AccessType::Paid => {
            let capacity = capacity.unwrap_or(0);
            if capacity <= 0 {
                return Err(AppError::validation("paid events require capacity > 0"));
            }
            if price <= 0 {
                return Err(AppError::validation("paid events require price > 0"));
            }
            (price, Some(capacity), Some(capacity))
        }
    };

    let poster_url = trim_optional(input.poster_url.as_deref());
    let homepage_url = trim_optional(input.homepage_url.as_deref());
    validate_url(poster_url.as_deref(), "poster_url")?;
    validate_url(homepage_url.as_deref(), "homepage_url")?;

    Ok(ValidatedEvent {
        title,
        description,
        category,
        start_time: input.start_time,
        end_time: input.end_time,
        venue_name,
        district,
        latitude,
        longitude,
        is_outdoor: input.is_outdoor.unwrap_or(false),
        access_type: input.access_type,
        price,
        capacity,
        remaining_capacity,
        poster_url,
        homepage_url,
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
) -> ApiResult<(StatusCode, Json<Event>)> {
    let organizer_id = organizer_scope(&user)?;
    let event = validate_event(input)?;

    let event_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO events (
            organizer_id, created_by, source, title, description, category,
            start_time, end_time, venue_name, district, latitude, longitude,
            is_outdoor, access_type, price, capacity, remaining_capacity,
            poster_url, homepage_url, status
        )
        VALUES (
            $1, $2, 'manual', $3, $4, $5,
            $6, $7, $8, $9, $10, $11,
            $12, $13, $14, $15, $16,
            $17, $18, 'published'
        )
        RETURNING id
        "#,
    )
    .bind(organizer_id)
    .bind(user.id)
    .bind(&event.title)
    .bind(&event.description)
    .bind(&event.category)
    .bind(event.start_time)
    .bind(event.end_time)
    .bind(&event.venue_name)
    .bind(&event.district)
    .bind(event.latitude)
    .bind(event.longitude)
    .bind(event.is_outdoor)
    .bind(event.access_type)
    .bind(event.price)
    .bind(event.capacity)
    .bind(event.remaining_capacity)
    .bind(&event.poster_url)
    .bind(&event.homepage_url)
    .fetch_one(&state.db)
    .await?;

    let created = crate::routes::helpers::fetch_event(&state.db, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    Ok((StatusCode::CREATED, Json(created)))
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
) -> ApiResult<Json<Page<Event>>> {
    if !matches!(user.role, UserRole::Organizer | UserRole::Admin) {
        return Err(AppError::forbidden(
            "Only organizer accounts can list events",
        ));
    }
    let (page, per_page) = pagination(query.page, query.per_page);

    let mut count_qb = QueryBuilder::<Postgres>::new("SELECT COUNT(*) FROM events e WHERE 1=1");
    if user.role != UserRole::Admin {
        let organizer_id = organizer_scope(&user)?;
        count_qb
            .push(" AND e.organizer_id = ")
            .push_bind(organizer_id);
    }
    if let Some(status) = query.status {
        count_qb.push(" AND e.status = ").push_bind(status);
    }
    let total: i64 = count_qb.build_query_scalar().fetch_one(&state.db).await?;

    let mut qb = QueryBuilder::<Postgres>::new(EVENT_SELECT);
    qb.push(" WHERE 1=1");
    if user.role != UserRole::Admin {
        let organizer_id = organizer_scope(&user)?;
        qb.push(" AND e.organizer_id = ").push_bind(organizer_id);
    }
    if let Some(status) = query.status {
        qb.push(" AND e.status = ").push_bind(status);
    }
    qb.push(" ORDER BY e.start_time DESC LIMIT ")
        .push_bind(per_page);
    qb.push(" OFFSET ").push_bind(offset(page, per_page));

    let events = qb.build_query_as::<Event>().fetch_all(&state.db).await?;
    Ok(Json(Page::new(events, page, per_page, total)))
}

async fn get_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<Event>> {
    require_event_manager(&user)?;
    let event = load_owned_event(&state.db, &user, event_id).await?;
    Ok(Json(event))
}

#[derive(Debug, Deserialize)]
struct EventUpdate {
    title: Option<String>,
    description: Option<String>,
    category: Option<String>,
    start_time: Option<DateTime<Utc>>,
    end_time: Option<DateTime<Utc>>,
    venue_name: Option<String>,
    district: Option<String>,
    latitude: Option<f64>,
    longitude: Option<f64>,
    is_outdoor: Option<bool>,
    price: Option<i32>,
    capacity: Option<i32>,
    poster_url: Option<String>,
    homepage_url: Option<String>,
    status: Option<EventStatus>,
}

async fn update_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<EventUpdate>,
) -> ApiResult<Json<Event>> {
    require_event_manager(&user)?;
    let mut tx = state.db.begin().await?;
    let event = load_owned_event_for_update(&mut tx, &user, event_id).await?;
    if matches!(event.status, EventStatus::Cancelled | EventStatus::Ended) {
        return Err(AppError::conflict(
            "Cancelled or ended events cannot be edited",
        ));
    }

    let title = input
        .title
        .as_deref()
        .map(|value| trim_required(value, "title", 200))
        .transpose()?;
    let category = input
        .category
        .as_deref()
        .map(|value| trim_required(value, "category", 80))
        .transpose()?;
    let venue_name = input
        .venue_name
        .as_deref()
        .map(|value| trim_required(value, "venue_name", 200))
        .transpose()?;
    let description = input
        .description
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    if let Some(Some(description)) = &description
        && description.chars().count() > 5_000
    {
        return Err(AppError::validation(
            "description must be at most 5000 characters",
        ));
    }
    let district = input
        .district
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    if let Some(Some(district)) = &district
        && district.chars().count() > 80
    {
        return Err(AppError::validation("district is too long"));
    }

    if input.latitude.is_some() || input.longitude.is_some() {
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

    let start_time = input.start_time.unwrap_or(event.start_time);
    let end_time = input.end_time.unwrap_or(event.end_time);
    if end_time < start_time {
        return Err(AppError::validation("end_time must be after start_time"));
    }
    let status = input.status.unwrap_or(event.status);
    if matches!(status, EventStatus::Cancelled | EventStatus::Ended) {
        return Err(AppError::validation(
            "Use the cancel endpoint to cancel an event; ended is automatic",
        ));
    }

    let (capacity, remaining_capacity) = match event.access_type {
        AccessType::FreeOpen => {
            if input.capacity.is_some() || input.price.unwrap_or(0) != 0 {
                return Err(AppError::validation(
                    "free_open events cannot have capacity or price",
                ));
            }
            (None, None)
        }
        AccessType::FreeBooking | AccessType::Paid => {
            let old_capacity = event.capacity.unwrap_or(0);
            let old_remaining = event.remaining_capacity.unwrap_or(0);
            let sold = (old_capacity - old_remaining).max(0);
            let new_capacity = input.capacity.unwrap_or(old_capacity);
            if new_capacity <= 0 {
                return Err(AppError::validation("capacity must be greater than zero"));
            }
            if new_capacity < sold {
                return Err(AppError::conflict(
                    "capacity cannot be lower than the number of sold tickets",
                ));
            }
            let new_price = input.price.unwrap_or(event.price);
            if event.access_type == AccessType::Paid && new_price <= 0 {
                return Err(AppError::validation("paid events require price > 0"));
            }
            if event.access_type == AccessType::FreeBooking
                && (new_price != 0 || input.price.unwrap_or(0) != 0)
            {
                return Err(AppError::validation(
                    "free_booking events must have price = 0",
                ));
            }
            (Some(new_capacity), Some(new_capacity - sold))
        }
    };

    let new_price = match event.access_type {
        AccessType::FreeOpen | AccessType::FreeBooking => 0,
        AccessType::Paid => input.price.unwrap_or(event.price),
    };
    if new_price < 0 {
        return Err(AppError::validation("price cannot be negative"));
    }
    let poster_url = input
        .poster_url
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    let homepage_url = input
        .homepage_url
        .as_deref()
        .map(|value| trim_optional(Some(value)));
    if let Some(Some(url)) = &poster_url {
        validate_url(Some(url), "poster_url")?;
    }
    if let Some(Some(url)) = &homepage_url {
        validate_url(Some(url), "homepage_url")?;
    }

    // The app sends every field on each save, so compare with the stored event: attendees are only
    // notified when something they care about actually changed.
    let notify = event.status != EventStatus::Cancelled
        && (input.start_time.is_some_and(|t| t != event.start_time)
            || input.end_time.is_some_and(|t| t != event.end_time)
            || title.as_deref().is_some_and(|v| v != event.title)
            || venue_name.as_deref().is_some_and(|v| v != event.venue_name)
            || district
                .as_ref()
                .is_some_and(|d| d.as_deref() != event.district.as_deref())
            || (input.latitude.is_some()
                && (input.latitude != event.latitude || input.longitude != event.longitude))
            || input.is_outdoor.is_some_and(|v| v != event.is_outdoor)
            || (input.status == Some(EventStatus::Postponed)
                && event.status != EventStatus::Postponed));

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
    if let Some(value) = &district {
        qb.push(", district = ").push_bind(value.clone());
    }
    if input.latitude.is_some() {
        qb.push(", latitude = ").push_bind(input.latitude);
        qb.push(", longitude = ").push_bind(input.longitude);
    }
    if input.start_time.is_some() {
        qb.push(", start_time = ").push_bind(start_time);
    }
    if input.end_time.is_some() {
        qb.push(", end_time = ").push_bind(end_time);
    }
    if let Some(value) = input.is_outdoor {
        qb.push(", is_outdoor = ").push_bind(value);
    }
    qb.push(", price = ").push_bind(new_price);
    qb.push(", capacity = ").push_bind(capacity);
    qb.push(", remaining_capacity = ")
        .push_bind(remaining_capacity);
    if let Some(value) = &poster_url {
        qb.push(", poster_url = ").push_bind(value.clone());
    }
    if let Some(value) = &homepage_url {
        qb.push(", homepage_url = ").push_bind(value.clone());
    }
    qb.push(", status = ").push_bind(status);
    qb.push(" WHERE id = ").push_bind(event.id);
    qb.push(" RETURNING id");

    let _: Uuid = qb.build_query_scalar().fetch_one(&mut *tx).await?;

    let updated = crate::routes::helpers::fetch_event_tx(&mut tx, event.id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    let batch = if notify {
        Some(notifications::create_event_updated(&mut tx, &updated).await?)
    } else {
        None
    };
    tx.commit().await?;

    if let Some(batch) = batch {
        notifications::spawn_push(state.clone(), batch, "event_updated", Some(event.id));
    }
    Ok(Json(updated))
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
) -> ApiResult<Json<Event>> {
    require_event_manager(&user)?;
    let mut tx = state.db.begin().await?;
    let event = load_owned_event_for_update(&mut tx, &user, event_id).await?;
    let reason = request
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("Cancelled by organizer")
        .to_string();
    crate::routes::helpers::ensure_no_nul(&reason, "reason")?;
    if reason.chars().count() > 500 {
        return Err(AppError::validation(
            "reason must be at most 500 characters",
        ));
    }
    if event.status == EventStatus::Cancelled {
        let current = crate::routes::helpers::fetch_event_tx(&mut tx, event.id)
            .await?
            .ok_or_else(|| AppError::not_found("Event not found"))?;
        tx.commit().await?;
        return Ok(Json(current));
    }
    if event.status == EventStatus::Ended {
        return Err(AppError::conflict("Ended events cannot be cancelled"));
    }

    sqlx::query("UPDATE events SET status = 'cancelled', updated_at = now() WHERE id = $1")
        .bind(event.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        r#"
        UPDATE tickets
        SET status = 'cancelled', cancelled_at = now(), updated_at = now()
        WHERE event_id = $1 AND status = 'registered'
        "#,
    )
    .bind(event.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE payments p
        SET status = 'refunded', updated_at = now()
        FROM tickets t
        WHERE p.ticket_id = t.id AND t.event_id = $1 AND p.status = 'success'
        "#,
    )
    .bind(event.id)
    .execute(&mut *tx)
    .await?;

    let batch = notifications::create_event_cancelled(&mut tx, &event, &reason).await?;
    let updated = crate::routes::helpers::fetch_event_tx(&mut tx, event.id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    tx.commit().await?;
    tracing::info!(event_id = %event.id, recipients = batch.user_ids.len(), "event cancelled");
    notifications::spawn_push(state.clone(), batch, "event_cancelled", Some(event.id));

    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
struct AttendeeQuery {
    status: Option<TicketStatus>,
    page: Option<i64>,
    per_page: Option<i64>,
}

async fn list_attendees(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<AttendeeQuery>,
) -> ApiResult<Json<Page<AttendeeRow>>> {
    require_event_manager(&user)?;
    let event = load_owned_event(&state.db, &user, event_id).await?;
    let (page, per_page) = pagination(query.page, query.per_page);

    let total: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM tickets t
        WHERE t.event_id = $1 AND ($2::text IS NULL OR t.status = $2)
        "#,
    )
    .bind(event.id)
    .bind(query.status)
    .fetch_one(&state.db)
    .await?;

    let rows = sqlx::query_as::<_, AttendeeRow>(
        r#"
        SELECT
            t.id AS ticket_id,
            u.id AS user_id,
            u.name,
            u.email,
            t.status,
            t.booked_at,
            t.scanned_at,
            p.amount,
            p.status AS payment_status
        FROM tickets t
        JOIN users u ON u.id = t.user_id
        LEFT JOIN payments p ON p.ticket_id = t.id
        WHERE t.event_id = $1 AND ($2::text IS NULL OR t.status = $2)
        ORDER BY t.booked_at DESC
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

// ---------------------------------------------------------------------------
// Staff management for the organizer's ticketing accounts
// ---------------------------------------------------------------------------
async fn list_staff(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<StaffRow>>> {
    let organizer_id = organizer_scope(&user)?;
    let staff = sqlx::query_as::<_, StaffRow>(
        r#"
        SELECT id, email, name, role, is_active, last_login_at
        FROM users
        WHERE organizer_id = $1 AND role IN ('organizer', 'ticketing')
        ORDER BY role, name
        LIMIT 200
        "#,
    )
    .bind(organizer_id)
    .fetch_all(&state.db)
    .await?;
    Ok(Json(staff))
}

#[derive(Debug, Deserialize)]
struct AddStaffRequest {
    email: String,
}

async fn add_staff(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<AddStaffRequest>,
) -> ApiResult<(StatusCode, Json<StaffRow>)> {
    let organizer_id = organizer_scope(&user)?;
    let email = request.email.trim().to_ascii_lowercase();
    crate::routes::helpers::ensure_no_nul(&email, "email")?;
    if email.is_empty() || !email.contains('@') || email.len() > 320 {
        return Err(AppError::validation("A valid email is required"));
    }
    let target = sqlx::query_as::<_, User>("SELECT * FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| {
            AppError::not_found("User not found; ask them to sign in to the app first")
        })?;

    if target.id == user.id {
        return Err(AppError::conflict("You cannot add yourself as staff"));
    }
    if target.role == UserRole::Admin {
        return Err(AppError::conflict(
            "Admin accounts cannot be assigned as staff",
        ));
    }
    if target.role == UserRole::Organizer {
        return Err(AppError::conflict(
            "Organizer accounts cannot be assigned as staff",
        ));
    }
    if target.organizer_id.is_some() && target.organizer_id != Some(organizer_id) {
        return Err(AppError::conflict(
            "This user already belongs to another organizer",
        ));
    }

    let mut tx = state.db.begin().await?;
    let staff = sqlx::query_as::<_, StaffRow>(
        r#"
        UPDATE users
        SET role = 'ticketing', organizer_id = $2, updated_at = now()
        WHERE id = $1
        RETURNING id, email, name, role, is_active, last_login_at
        "#,
    )
    .bind(target.id)
    .bind(organizer_id)
    .fetch_one(&mut *tx)
    .await?;

    // Staff are added without asking them first, so tell them who did it and how to leave.
    let organizer_name: String = sqlx::query_scalar("SELECT name FROM organizers WHERE id = $1")
        .bind(organizer_id)
        .fetch_one(&mut *tx)
        .await?;
    let title = "You were added as gate staff".to_string();
    let body = format!(
        "{organizer_name} added you as gate staff. Don't know them? Open SeoRoute and tap \"Leave staff role\"."
    );
    notifications::insert_one(
        &mut tx,
        target.id,
        None,
        NotificationType::General,
        &title,
        &body,
    )
    .await?;
    tx.commit().await?;

    tracing::info!(
        organizer_user_id = %user.id,
        organizer_id = %organizer_id,
        target_id = %target.id,
        old_role = ?target.role,
        "organizer added gate staff"
    );
    notifications::spawn_push(
        state.clone(),
        notifications::NotificationBatch {
            user_ids: vec![target.id],
            title,
            body,
        },
        "general",
        None,
    );
    Ok((StatusCode::CREATED, Json(staff)))
}

async fn remove_staff(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(staff_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    let organizer_id = organizer_scope(&user)?;
    let target =
        sqlx::query_as::<_, User>("SELECT * FROM users WHERE id = $1 AND organizer_id = $2")
            .bind(staff_id)
            .bind(organizer_id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::not_found("Staff member not found"))?;
    if target.role != UserRole::Ticketing {
        return Err(AppError::conflict(
            "Only ticketing staff can be removed from the organizer",
        ));
    }

    sqlx::query(
        "UPDATE users SET role = 'attendee', organizer_id = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(staff_id)
    .execute(&state.db)
    .await?;
    tracing::info!(
        organizer_user_id = %user.id,
        organizer_id = %organizer_id,
        target_id = %staff_id,
        "organizer removed gate staff"
    );
    Ok(StatusCode::NO_CONTENT)
}

// ---------------------------------------------------------------------------
// Cover image upload (bytes kept in event_posters, served by GET /events/{id}/poster)
// ---------------------------------------------------------------------------
const MAX_POSTER_BYTES: usize = 2 * 1024 * 1024;

async fn upload_poster(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    body: Bytes,
) -> ApiResult<Json<serde_json::Value>> {
    require_event_manager(&user)?;
    if body.len() > MAX_POSTER_BYTES {
        return Err(AppError::validation("Cover image must be at most 2 MB"));
    }
    let content_type = sniff_image_type(&body)
        .ok_or_else(|| AppError::validation("Cover image must be a JPEG, PNG or WEBP file"))?;

    let mut tx = state.db.begin().await?;
    let event = load_owned_event_for_update(&mut tx, &user, event_id).await?;
    if matches!(event.status, EventStatus::Cancelled | EventStatus::Ended) {
        return Err(AppError::conflict(
            "Cancelled or ended events cannot be edited",
        ));
    }
    let updated_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO event_posters (event_id, content_type, data)
        VALUES ($1, $2, $3)
        ON CONFLICT (event_id) DO UPDATE
        SET content_type = EXCLUDED.content_type, data = EXCLUDED.data, updated_at = NOW()
        RETURNING updated_at
        "#,
    )
    .bind(event_id)
    .bind(content_type)
    .bind(body.as_ref())
    .fetch_one(&mut *tx)
    .await?;
    // Relative URL so no public base URL is configured; ?v= changes with each upload to bust caches.
    let poster_url = format!(
        "/api/v1/events/{event_id}/poster?v={}",
        updated_at.timestamp_millis()
    );
    sqlx::query("UPDATE events SET poster_url = $2 WHERE id = $1")
        .bind(event_id)
        .bind(&poster_url)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    tracing::info!(organizer_user_id = %user.id, event_id = %event_id, bytes = body.len(), "event poster uploaded");
    Ok(Json(serde_json::json!({ "poster_url": poster_url })))
}
