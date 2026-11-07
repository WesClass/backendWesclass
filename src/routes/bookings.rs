use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath, ApiQuery};
use crate::models::{
    Booking, BookingStatus, BookingView, Event, EventBrief, EventStatus, Page, Ticket,
    TicketStatus, TicketView,
};
use crate::routes::helpers::{active_booking_count, load_event_for_update, offset, pagination};
use crate::services::notifications;
use crate::services::tickets::{MAX_TTL_SECS, MIN_TTL_SECS, QR_ALGORITHM};
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/events/{id}/bookings", post(create_booking))
        .route("/me/bookings", get(list_bookings))
        .route("/me/bookings/{id}", delete(cancel_booking))
        .route("/me/tickets", get(list_tickets))
        .route("/me/tickets/{id}/qr", get(get_ticket_qr))
}

#[derive(Debug, Deserialize)]
struct BookingRequest {
    payment_method: Option<String>,
}

async fn create_booking(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<BookingRequest>,
) -> ApiResult<(StatusCode, Json<BookingView>)> {
    let mut tx = state.db.begin().await?;
    let event = load_event_for_update(&mut tx, event_id).await?;

    if event.status != EventStatus::Published {
        return Err(AppError::conflict("This event is not open for booking"));
    }
    if event.starts_at <= Utc::now() {
        return Err(AppError::conflict("This event has already started"));
    }

    if let Some(capacity) = event.capacity {
        let booked = active_booking_count(&mut tx, event.id).await?;
        if booked >= capacity as i64 {
            return Err(AppError::conflict("This event is sold out"));
        }
    }

    let existing: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM bookings WHERE event_id = $1 AND user_id = $2 AND status <> 'cancelled'",
    )
    .bind(event.id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if existing > 0 {
        return Err(AppError::conflict(
            "You already have an active booking for this event",
        ));
    }

    let is_paid = event.price_krw > 0;
    if is_paid && request.payment_method.as_deref() != Some("simulated") {
        return Err(AppError::validation(
            "This is a paid event; payment_method must be \"simulated\"",
        ));
    }
    let payment_status = if is_paid {
        "simulated_paid"
    } else {
        "not_required"
    };
    let payment_ref = is_paid.then(|| format!("SIM-{}", Uuid::new_v4()));

    let booking = sqlx::query_as::<_, Booking>(
        r#"
        INSERT INTO bookings (event_id, user_id, payment_status, payment_ref)
        VALUES ($1, $2, $3, $4)
        RETURNING *
        "#,
    )
    .bind(event.id)
    .bind(user.id)
    .bind(payment_status)
    .bind(&payment_ref)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| match error {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => {
            AppError::conflict("You already have an active booking for this event")
        }
        other => AppError::from(other),
    })?;

    let ticket = sqlx::query_as::<_, Ticket>(
        r#"
        INSERT INTO tickets (booking_id, event_id, user_id)
        VALUES ($1, $2, $3)
        RETURNING *
        "#,
    )
    .bind(booking.id)
    .bind(event.id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;

    notifications::enqueue_booking_confirmed(&mut tx, user.id, booking.id, &event).await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(BookingView {
            booking,
            event: EventBrief::from(&event),
            ticket,
        }),
    ))
}

#[derive(Debug, Deserialize)]
struct PageQuery {
    page: Option<i64>,
    per_page: Option<i64>,
}

async fn list_bookings(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Page<BookingView>>> {
    let (page, per_page) = pagination(query.page, query.per_page);
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM bookings WHERE user_id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;

    let bookings = sqlx::query_as::<_, Booking>(
        r#"
        SELECT * FROM bookings
        WHERE user_id = $1
        ORDER BY booked_at DESC
        LIMIT $2 OFFSET $3
        "#,
    )
    .bind(user.id)
    .bind(per_page)
    .bind(offset(page, per_page))
    .fetch_all(&state.db)
    .await?;

    let data = hydrate_bookings(&state.db, bookings).await?;
    Ok(Json(Page::new(data, page, per_page, total)))
}

async fn hydrate_bookings(pool: &PgPool, bookings: Vec<Booking>) -> ApiResult<Vec<BookingView>> {
    if bookings.is_empty() {
        return Ok(Vec::new());
    }
    let event_ids: Vec<Uuid> = bookings.iter().map(|booking| booking.event_id).collect();
    let booking_ids: Vec<Uuid> = bookings.iter().map(|booking| booking.id).collect();

    let events = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = ANY($1)")
        .bind(&event_ids)
        .fetch_all(pool)
        .await?;
    let tickets = sqlx::query_as::<_, Ticket>("SELECT * FROM tickets WHERE booking_id = ANY($1)")
        .bind(&booking_ids)
        .fetch_all(pool)
        .await?;

    let event_map: HashMap<Uuid, Event> =
        events.into_iter().map(|event| (event.id, event)).collect();
    let ticket_map: HashMap<Uuid, Ticket> = tickets
        .into_iter()
        .map(|ticket| (ticket.booking_id, ticket))
        .collect();

    Ok(bookings
        .into_iter()
        .filter_map(|booking| {
            let event = event_map.get(&booking.event_id)?;
            let ticket = ticket_map.get(&booking.id)?;
            Some(BookingView {
                event: EventBrief::from(event),
                booking,
                ticket: ticket.clone(),
            })
        })
        .collect())
}

async fn cancel_booking(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(booking_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    let mut tx = state.db.begin().await?;
    let booking = sqlx::query_as::<_, Booking>(
        "SELECT * FROM bookings WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(booking_id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::not_found("Booking not found"))?;

    if booking.status != BookingStatus::Confirmed {
        return Err(AppError::conflict("This booking cannot be cancelled"));
    }

    let event = load_event_for_update(&mut tx, booking.event_id).await?;
    if event.starts_at <= Utc::now() {
        return Err(AppError::conflict(
            "Bookings cannot be cancelled after the event has started",
        ));
    }

    sqlx::query(
        r#"
        UPDATE bookings
        SET status = 'cancelled',
            cancelled_at = now(),
            payment_status = CASE
                WHEN payment_status = 'simulated_paid' THEN 'simulated_refunded'
                ELSE payment_status
            END,
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(booking.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE tickets
        SET status = 'cancelled', updated_at = now()
        WHERE booking_id = $1 AND status <> 'cancelled'
        "#,
    )
    .bind(booking.id)
    .execute(&mut *tx)
    .await?;

    notifications::enqueue_booking_cancelled(&mut tx, user.id, &event).await?;
    tx.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}

async fn list_tickets(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Page<TicketView>>> {
    let (page, per_page) = pagination(query.page, query.per_page);
    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tickets WHERE user_id = $1")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;

    let tickets = sqlx::query_as::<_, Ticket>(
        r#"
        SELECT * FROM tickets
        WHERE user_id = $1
        ORDER BY created_at DESC
        LIMIT $2 OFFSET $3
        "#,
    )
    .bind(user.id)
    .bind(per_page)
    .bind(offset(page, per_page))
    .fetch_all(&state.db)
    .await?;

    if tickets.is_empty() {
        return Ok(Json(Page::new(Vec::new(), page, per_page, total)));
    }

    let event_ids: Vec<Uuid> = tickets.iter().map(|ticket| ticket.event_id).collect();
    let events = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = ANY($1)")
        .bind(&event_ids)
        .fetch_all(&state.db)
        .await?;
    let event_map: HashMap<Uuid, Event> =
        events.into_iter().map(|event| (event.id, event)).collect();

    let data = tickets
        .into_iter()
        .filter_map(|ticket| {
            let event = event_map.get(&ticket.event_id)?;
            Some(TicketView {
                event: EventBrief::from(event),
                ticket,
            })
        })
        .collect();

    Ok(Json(Page::new(data, page, per_page, total)))
}

#[derive(Debug, Deserialize)]
struct QrQuery {
    ttl: Option<i64>,
}

#[derive(Debug, Serialize)]
struct QrResponse {
    token: String,
    expires_at: chrono::DateTime<Utc>,
    ttl_secs: i64,
    algorithm: &'static str,
    key_id: String,
    public_key: String,
    event: EventBrief,
}

async fn get_ticket_qr(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(ticket_id): ApiPath<Uuid>,
    ApiQuery(query): ApiQuery<QrQuery>,
) -> ApiResult<Json<QrResponse>> {
    let ticket =
        sqlx::query_as::<_, Ticket>("SELECT * FROM tickets WHERE id = $1 AND user_id = $2")
            .bind(ticket_id)
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::not_found("Ticket not found"))?;

    if ticket.status != TicketStatus::Active {
        return Err(AppError::conflict("This ticket is no longer active"));
    }

    let booking = sqlx::query_as::<_, Booking>("SELECT * FROM bookings WHERE id = $1")
        .bind(ticket.booking_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("Booking not found"))?;
    if booking.status != BookingStatus::Confirmed {
        return Err(AppError::conflict("This booking is not active"));
    }

    let event = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = $1")
        .bind(ticket.event_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    if event.status != EventStatus::Published {
        return Err(AppError::conflict("This event is not active"));
    }
    if let Some(ends_at) = event.ends_at
        && ends_at < Utc::now()
    {
        return Err(AppError::conflict("This event has ended"));
    }

    let ttl = query
        .ttl
        .unwrap_or(state.signer.default_ttl_secs())
        .clamp(MIN_TTL_SECS, MAX_TTL_SECS);
    let (token, expires_at) = state.signer.issue(ticket.id, event.id, Some(ttl));

    Ok(Json(QrResponse {
        token,
        expires_at,
        ttl_secs: ttl,
        algorithm: QR_ALGORITHM,
        key_id: state.signer.key_id().to_string(),
        public_key: state.signer.public_key_base64(),
        event: EventBrief::from(&event),
    }))
}
