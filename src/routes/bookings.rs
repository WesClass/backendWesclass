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
    AccessType, Event, EventBrief, EventStatus, Page, Payment, PaymentMethod, Ticket, TicketStatus,
    TicketView,
};
use crate::routes::helpers::{
    EVENT_SELECT, fetch_event, load_event_for_update, offset, pagination,
};
use crate::services::notifications::{self, NotificationBatch};
use crate::services::tickets::{generate_ticket_secret, qr_token_view};
use crate::state::AppState;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/events/{id}/book", post(book_event))
        .route("/events/{id}/bookings", post(book_event))
        .route("/tickets/{id}", delete(cancel_ticket))
        .route("/me/bookings/{id}", delete(cancel_ticket))
        .route("/me/bookings", get(list_tickets))
        .route("/me/tickets", get(list_tickets))
        .route("/me/tickets/{id}/qr", get(get_ticket_qr))
        .route("/me/dashboard", get(get_dashboard))
        .route("/me/interests", get(list_interests))
}

#[derive(Debug, Deserialize)]
struct BookRequest {
    payment_method: Option<PaymentMethod>,
}

async fn book_event(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<BookRequest>,
) -> ApiResult<(StatusCode, Json<TicketView>)> {
    let mut tx = state.db.begin().await?;
    let event = load_event_for_update(&mut tx, event_id).await?;

    if event.status != EventStatus::Published {
        return Err(AppError::conflict("This event is not open for booking"));
    }
    if event.access_type == AccessType::FreeOpen {
        return Err(AppError::conflict(
            "This is a free_open event; use the interested button instead of booking",
        ));
    }
    if event.end_time < Utc::now() {
        return Err(AppError::conflict("This event has ended"));
    }

    // Atomic quota reservation from SeoRouteDB reference_queries.sql.
    let remaining: Option<i32> = sqlx::query_scalar(
        r#"
        UPDATE events
        SET remaining_capacity = remaining_capacity - 1, updated_at = now()
        WHERE id = $1
          AND access_type IN ('free_booking', 'paid')
          AND status = 'published'
          AND remaining_capacity > 0
        RETURNING remaining_capacity
        "#,
    )
    .bind(event.id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(remaining_capacity) = remaining else {
        return Err(AppError::conflict("This event is sold out or not bookable"));
    };

    let ticket_secret = generate_ticket_secret();
    let ticket = sqlx::query_as::<_, Ticket>(
        r#"
        INSERT INTO tickets (event_id, user_id, ticket_secret, status)
        VALUES ($1, $2, $3, 'registered')
        RETURNING *
        "#,
    )
    .bind(event.id)
    .bind(user.id)
    .bind(&ticket_secret)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| match error {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => {
            AppError::conflict("You already have an active ticket for this event")
        }
        other => AppError::from(other),
    })?;

    let payment = if event.access_type == AccessType::Paid {
        let method = request
            .payment_method
            .unwrap_or(PaymentMethod::SimulatedCard);
        Some(
            sqlx::query_as::<_, Payment>(
                r#"
                INSERT INTO payments (ticket_id, user_id, amount, method, status, paid_at)
                VALUES ($1, $2, $3, $4, 'success', now())
                RETURNING *
                "#,
            )
            .bind(ticket.id)
            .bind(user.id)
            .bind(event.price)
            .bind(method)
            .fetch_one(&mut *tx)
            .await?,
        )
    } else {
        None
    };

    let batch = notifications::create_booking_confirmed(&mut tx, user.id, &event).await?;
    tx.commit().await?;
    notifications::spawn_push(state.clone(), batch, "booking_confirmed", Some(event.id));

    let mut event = event;
    event.remaining_capacity = Some(remaining_capacity);
    let response = TicketView {
        ticket,
        event: EventBrief::from(&event),
        payment,
    };
    Ok((StatusCode::CREATED, Json(response)))
}

async fn cancel_ticket(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(ticket_id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    let mut tx = state.db.begin().await?;
    let snapshot =
        sqlx::query_as::<_, Ticket>("SELECT * FROM tickets WHERE id = $1 AND user_id = $2")
            .bind(ticket_id)
            .bind(user.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| AppError::not_found("Ticket not found"))?;

    // Lock order matches event cancellation and booking: event first, then ticket.
    let event = load_event_for_update(&mut tx, snapshot.event_id).await?;
    let ticket = sqlx::query_as::<_, Ticket>(
        "SELECT * FROM tickets WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(ticket_id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::not_found("Ticket not found"))?;

    if ticket.status != TicketStatus::Registered {
        return Err(AppError::conflict("This ticket cannot be cancelled"));
    }
    if event.end_time < Utc::now() {
        return Err(AppError::conflict("This event has ended"));
    }

    sqlx::query(
        "UPDATE tickets SET status = 'cancelled', cancelled_at = now(), updated_at = now() WHERE id = $1",
    )
    .bind(ticket.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE events
        SET remaining_capacity = remaining_capacity + 1, updated_at = now()
        WHERE id = $1 AND remaining_capacity IS NOT NULL
        "#,
    )
    .bind(event.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE payments SET status = 'refunded', updated_at = now() WHERE ticket_id = $1 AND status = 'success'",
    )
    .bind(ticket.id)
    .execute(&mut *tx)
    .await?;

    let title = "Booking cancelled".to_string();
    let body = format!(
        "Your ticket for \"{}\" on {} has been cancelled.",
        event.title,
        notifications::format_event_time(event.start_time)
    );
    notifications::insert_one(
        &mut tx,
        user.id,
        Some(event.id),
        crate::models::NotificationType::General,
        &title,
        &body,
    )
    .await?;
    let batch = NotificationBatch {
        user_ids: vec![user.id],
        title,
        body,
    };
    tx.commit().await?;
    notifications::spawn_push(state.clone(), batch, "booking_cancelled", Some(event.id));

    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct PageQuery {
    page: Option<i64>,
    per_page: Option<i64>,
    /// `upcoming`, `past` or `cancelled` (the My Tickets tabs). Omitted: every ticket, newest booking first.
    scope: Option<String>,
}

/// Extra WHERE clause and ORDER BY for each My Tickets tab, matching the app's former local filter:
/// cancelled = ticket or event cancelled; past = otherwise attended, ended or already over;
/// upcoming = everything else, soonest first. Static SQL only, never user input.
fn ticket_scope_sql(scope: Option<&str>) -> ApiResult<(&'static str, &'static str)> {
    match scope.map(str::trim).filter(|scope| !scope.is_empty()) {
        None => Ok(("", "t.booked_at DESC")),
        Some("cancelled") => Ok((
            " AND (t.status = 'cancelled' OR e.status = 'cancelled')",
            "t.booked_at DESC",
        )),
        Some("past") => Ok((
            " AND t.status <> 'cancelled' AND e.status <> 'cancelled' \
              AND (t.status = 'attended' OR e.status = 'ended' OR e.end_time <= now())",
            "e.end_time DESC",
        )),
        Some("upcoming") => Ok((
            " AND t.status = 'registered' AND e.status NOT IN ('cancelled', 'ended') \
              AND e.end_time > now()",
            "e.start_time ASC",
        )),
        Some(_) => Err(AppError::validation(
            "scope must be one of upcoming, past, cancelled",
        )),
    }
}

async fn list_tickets(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiQuery(query): ApiQuery<PageQuery>,
) -> ApiResult<Json<Page<TicketView>>> {
    let (page, per_page) = pagination(query.page, query.per_page);
    let (scope_filter, order_by) = ticket_scope_sql(query.scope.as_deref())?;
    let total: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM tickets t JOIN events e ON e.id = t.event_id WHERE t.user_id = $1{scope_filter}"
    ))
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;
    let tickets = sqlx::query_as::<_, Ticket>(&format!(
        r#"
        SELECT t.* FROM tickets t
        JOIN events e ON e.id = t.event_id
        WHERE t.user_id = $1{scope_filter}
        ORDER BY {order_by}, t.id
        LIMIT $2 OFFSET $3
        "#
    ))
    .bind(user.id)
    .bind(per_page)
    .bind(offset(page, per_page))
    .fetch_all(&state.db)
    .await?;

    let data = hydrate_tickets(&state.db, tickets).await?;
    Ok(Json(Page::new(data, page, per_page, total)))
}

async fn hydrate_tickets(pool: &PgPool, tickets: Vec<Ticket>) -> ApiResult<Vec<TicketView>> {
    if tickets.is_empty() {
        return Ok(Vec::new());
    }
    let event_ids: Vec<Uuid> = tickets.iter().map(|ticket| ticket.event_id).collect();
    let ticket_ids: Vec<Uuid> = tickets.iter().map(|ticket| ticket.id).collect();

    let events = sqlx::query_as::<_, Event>(&format!("{EVENT_SELECT} WHERE e.id = ANY($1)"))
        .bind(&event_ids)
        .fetch_all(pool)
        .await?;
    let payments = sqlx::query_as::<_, Payment>("SELECT * FROM payments WHERE ticket_id = ANY($1)")
        .bind(&ticket_ids)
        .fetch_all(pool)
        .await?;

    let event_map: HashMap<Uuid, Event> =
        events.into_iter().map(|event| (event.id, event)).collect();
    let payment_map: HashMap<Uuid, Payment> = payments
        .into_iter()
        .map(|payment| (payment.ticket_id, payment))
        .collect();

    Ok(tickets
        .into_iter()
        .filter_map(|ticket| {
            let event = event_map.get(&ticket.event_id)?;
            Some(TicketView {
                event: EventBrief::from(event),
                payment: payment_map.get(&ticket.id).cloned(),
                ticket,
            })
        })
        .collect())
}

#[derive(Debug, Serialize)]
struct QrResponse {
    #[serde(flatten)]
    qr: crate::services::tickets::QrTokenView,
    event: EventBrief,
}

async fn get_ticket_qr(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(ticket_id): ApiPath<Uuid>,
) -> ApiResult<Json<QrResponse>> {
    let ticket =
        sqlx::query_as::<_, Ticket>("SELECT * FROM tickets WHERE id = $1 AND user_id = $2")
            .bind(ticket_id)
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(|| AppError::not_found("Ticket not found"))?;

    if ticket.status != TicketStatus::Registered {
        return Err(AppError::conflict("This ticket is no longer active"));
    }
    let event = fetch_event(&state.db, ticket.event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    if !matches!(
        event.status,
        EventStatus::Published | EventStatus::Postponed
    ) {
        return Err(AppError::conflict("This event is not active"));
    }
    if event.end_time < Utc::now() {
        return Err(AppError::conflict("This event has ended"));
    }

    Ok(Json(QrResponse {
        qr: qr_token_view(
            ticket.id,
            &ticket.ticket_secret,
            Utc::now(),
            state.config.qr_period_secs,
        ),
        event: EventBrief::from(&event),
    }))
}

#[derive(Debug, Serialize)]
struct Dashboard {
    active_tickets: Vec<TicketView>,
    interests: Vec<Event>,
    history: Vec<TicketView>,
}

async fn get_dashboard(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Dashboard>> {
    let active = sqlx::query_as::<_, Ticket>(
        r#"
        SELECT * FROM tickets
        WHERE user_id = $1 AND status = 'registered'
        ORDER BY booked_at DESC
        LIMIT 100
        "#,
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let active_tickets = hydrate_tickets(&state.db, active).await?;

    let interests_sql = format!(
        "{EVENT_SELECT} JOIN event_interests ei ON ei.event_id = e.id WHERE ei.user_id = $1 ORDER BY e.start_time LIMIT 50"
    );
    let interests = sqlx::query_as::<_, Event>(&interests_sql)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?;

    let history = sqlx::query_as::<_, Ticket>(
        r#"
        SELECT * FROM tickets
        WHERE user_id = $1 AND status IN ('attended', 'cancelled')
        ORDER BY booked_at DESC
        LIMIT 100
        "#,
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;
    let history = hydrate_tickets(&state.db, history).await?;

    Ok(Json(Dashboard {
        active_tickets,
        interests,
        history,
    }))
}

async fn list_interests(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Event>>> {
    let sql = format!(
        "{EVENT_SELECT} JOIN event_interests ei ON ei.event_id = e.id WHERE ei.user_id = $1 ORDER BY e.start_time LIMIT 200"
    );
    let events = sqlx::query_as::<_, Event>(&sql)
        .bind(user.id)
        .fetch_all(&state.db)
        .await?;
    Ok(Json(events))
}
