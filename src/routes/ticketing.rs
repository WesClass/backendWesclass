use axum::Json;
use axum::extract::State;
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{FromRow, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath};
use crate::models::{
    Event, EventBrief, EventStatus, ScanResult, Ticket, TicketManifestRow, TicketScan,
    TicketStatus, User, UserRole,
};
use crate::routes::helpers::{EVENT_SELECT, ensure_scanner_access, fetch_event};
use crate::services::tickets::{QrCheck, verify_token};
use crate::state::AppState;

const MAX_BATCH_SIZE: usize = 200;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/ticketing/events", get(list_events))
        .route("/ticketing/events/{id}/tickets", get(download_tickets))
        .route("/ticketing/events/{id}/stats", get(get_stats))
        .route("/ticketing/events/{id}/check-in", post(check_in))
        .route("/ticketing/events/{id}/scans", post(sync_scans))
}

fn require_scanner(user: &User) -> ApiResult<()> {
    if matches!(
        user.role,
        UserRole::Ticketing | UserRole::Organizer | UserRole::Admin
    ) {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "Only ticketing staff can use gate endpoints",
        ))
    }
}

async fn load_scannable_event(state: &AppState, user: &User, event_id: Uuid) -> ApiResult<Event> {
    require_scanner(user)?;
    let event = fetch_event(&state.db, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    ensure_scanner_access(user, &event)?;
    Ok(event)
}

async fn list_events(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Event>>> {
    require_scanner(&user)?;

    let mut qb = QueryBuilder::<Postgres>::new(EVENT_SELECT);
    qb.push(
        " WHERE e.status IN ('published', 'postponed') AND e.end_time >= now() - interval '1 day'",
    );
    if user.role != UserRole::Admin {
        let organizer_id = user
            .organizer_id
            .ok_or_else(|| AppError::forbidden("Account is not linked to an organizer"))?;
        qb.push(" AND e.organizer_id = ").push_bind(organizer_id);
    }
    qb.push(" ORDER BY e.start_time ASC LIMIT 200");

    let events = qb.build_query_as::<Event>().fetch_all(&state.db).await?;
    Ok(Json(events))
}

#[derive(Debug, Serialize)]
struct TicketManifest {
    event: EventBrief,
    tickets: Vec<TicketManifestRow>,
}

async fn download_tickets(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<TicketManifest>> {
    let event = load_scannable_event(&state, &user, event_id).await?;
    let tickets = sqlx::query_as::<_, TicketManifestRow>(
        r#"
        SELECT id, ticket_secret, status, scanned_at
        FROM tickets
        WHERE event_id = $1 AND status IN ('registered', 'attended')
        ORDER BY id
        "#,
    )
    .bind(event.id)
    .fetch_all(&state.db)
    .await?;

    Ok(Json(TicketManifest {
        event: EventBrief::from(&event),
        tickets,
    }))
}

#[derive(Debug, FromRow)]
struct TicketCounts {
    checked_in: i64,
    not_yet: i64,
    total: i64,
}

async fn get_stats(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let event = load_scannable_event(&state, &user, event_id).await?;
    let counts = sqlx::query_as::<_, TicketCounts>(
        r#"
        SELECT
            COUNT(*) FILTER (WHERE status = 'attended') AS checked_in,
            COUNT(*) FILTER (WHERE status = 'registered') AS not_yet,
            COUNT(*) FILTER (WHERE status <> 'cancelled') AS total
        FROM tickets
        WHERE event_id = $1
        "#,
    )
    .bind(event.id)
    .fetch_one(&state.db)
    .await?;

    Ok(Json(json!({
        "event_id": event.id,
        "checked_in": counts.checked_in,
        "not_yet": counts.not_yet,
        "total": counts.total,
        "server_time": Utc::now(),
    })))
}

#[derive(Debug, Deserialize)]
struct CheckInRequest {
    qr_token: String,
    device_id: Option<String>,
}

async fn check_in(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<CheckInRequest>,
) -> ApiResult<Json<TicketScan>> {
    let event = load_scannable_event(&state, &user, event_id).await?;
    let qr_token = request.qr_token.trim();
    if qr_token.is_empty() || qr_token.chars().count() > 4_096 {
        return Err(AppError::validation("A valid qr_token is required"));
    }
    let device_id = normalize_device_id(request.device_id.as_deref());

    let mut tx = state.db.begin().await?;
    let scan = process_scan(
        &mut tx,
        &state,
        &event,
        &user,
        &device_id,
        Uuid::new_v4(),
        None,
        Some(qr_token),
        Utc::now(),
        false,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(scan))
}

#[derive(Debug, Deserialize)]
struct SyncRequest {
    device_id: Option<String>,
    scans: Vec<SyncScan>,
}

#[derive(Debug, Deserialize)]
struct SyncScan {
    client_scan_id: Uuid,
    ticket_id: Option<Uuid>,
    qr_token: Option<String>,
    scanned_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
struct SyncResponse {
    synced: usize,
    results: Vec<TicketScan>,
}

async fn sync_scans(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<SyncRequest>,
) -> ApiResult<Json<SyncResponse>> {
    let event = load_scannable_event(&state, &user, event_id).await?;
    if request.scans.is_empty() {
        return Err(AppError::validation("scans cannot be empty"));
    }
    if request.scans.len() > MAX_BATCH_SIZE {
        return Err(AppError::validation(format!(
            "scans cannot contain more than {MAX_BATCH_SIZE} items"
        )));
    }
    let device_id = normalize_device_id(request.device_id.as_deref());

    let mut tx = state.db.begin().await?;
    let mut results = Vec::with_capacity(request.scans.len());
    for scan in &request.scans {
        let now = Utc::now();
        let scanned_at = if scan.scanned_at > now + chrono::Duration::minutes(5)
            || scan.scanned_at < now - chrono::Duration::days(7)
        {
            now
        } else {
            scan.scanned_at
        };
        results.push(
            process_scan(
                &mut tx,
                &state,
                &event,
                &user,
                &device_id,
                scan.client_scan_id,
                scan.ticket_id,
                scan.qr_token.as_deref(),
                scanned_at,
                true,
            )
            .await?,
        );
    }
    tx.commit().await?;

    Ok(Json(SyncResponse {
        synced: results.len(),
        results,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn process_scan(
    tx: &mut Transaction<'_, Postgres>,
    state: &AppState,
    event: &Event,
    scanner: &User,
    device_id: &str,
    client_scan_id: Uuid,
    ticket_id: Option<Uuid>,
    qr_token: Option<&str>,
    scanned_at: DateTime<Utc>,
    offline: bool,
) -> ApiResult<TicketScan> {
    if let Some(existing) =
        sqlx::query_as::<_, TicketScan>("SELECT * FROM ticket_scans WHERE client_scan_id = $1")
            .bind(client_scan_id)
            .fetch_optional(&mut **tx)
            .await?
    {
        if existing.event_id != event.id {
            return Err(AppError::conflict(
                "client_scan_id is already used by another event",
            ));
        }
        return Ok(existing);
    }

    let mut ticket: Option<Ticket> = None;
    let resolved_ticket_id = match ticket_id {
        Some(ticket_id) => Some(ticket_id),
        None => qr_token.and_then(|token| {
            token
                .split_once(':')
                .and_then(|(ticket_id, _)| Uuid::parse_str(ticket_id.trim()).ok())
        }),
    };

    if let Some(ticket_id) = resolved_ticket_id {
        ticket = sqlx::query_as::<_, Ticket>("SELECT * FROM tickets WHERE id = $1 FOR UPDATE")
            .bind(ticket_id)
            .fetch_optional(&mut **tx)
            .await?;
    }

    let result;
    let mut stored_ticket_id = ticket.as_ref().map(|ticket| ticket.id);

    match &ticket {
        None => {
            result = ScanResult::Invalid;
        }
        Some(ticket) if ticket.event_id != event.id => {
            result = ScanResult::Invalid;
            stored_ticket_id = None;
        }
        Some(ticket)
            if !matches!(
                event.status,
                EventStatus::Published | EventStatus::Postponed
            ) =>
        {
            result = ScanResult::Invalid;
            stored_ticket_id = Some(ticket.id);
            tracing::debug!(ticket_id = %ticket.id, offline, "scan rejected: event inactive");
        }
        Some(ticket) => {
            let token_result = match qr_token {
                Some(token) => verify_token(
                    token,
                    ticket.id,
                    &ticket.ticket_secret,
                    scanned_at,
                    state.config.qr_period_secs,
                ),
                None => QrCheck::Malformed,
            };

            match token_result {
                QrCheck::Expired => {
                    result = ScanResult::Expired;
                }
                QrCheck::Malformed | QrCheck::Invalid => {
                    result = ScanResult::Invalid;
                }
                QrCheck::Valid { .. } => match ticket.status {
                    TicketStatus::Cancelled => {
                        result = ScanResult::Invalid;
                    }
                    TicketStatus::Attended => {
                        if let Some(previous) = ticket.scanned_at
                            && previous <= scanned_at
                        {
                            result = if offline {
                                ScanResult::Duplicate
                            } else {
                                ScanResult::AlreadyUsed
                            };
                        } else {
                            mark_attended(tx, ticket, scanned_at, scanner.id).await?;
                            result = ScanResult::Accepted;
                        }
                    }
                    TicketStatus::Registered => {
                        mark_attended(tx, ticket, scanned_at, scanner.id).await?;
                        result = ScanResult::Accepted;
                    }
                },
            }
        }
    }

    let insert = sqlx::query_as::<_, TicketScan>(
        r#"
        INSERT INTO ticket_scans (
            client_scan_id, ticket_id, event_id, scanner_user_id,
            device_id, result, scanned_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT (client_scan_id) DO NOTHING
        RETURNING *
        "#,
    )
    .bind(client_scan_id)
    .bind(stored_ticket_id)
    .bind(event.id)
    .bind(scanner.id)
    .bind(device_id)
    .bind(result)
    .bind(scanned_at)
    .fetch_optional(&mut **tx)
    .await?;

    match insert {
        Some(scan) => Ok(scan),
        None => sqlx::query_as::<_, TicketScan>(
            "SELECT * FROM ticket_scans WHERE client_scan_id = $1 AND event_id = $2",
        )
        .bind(client_scan_id)
        .bind(event.id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::conflict("client_scan_id is already used by another event")),
    }
}

async fn mark_attended(
    tx: &mut Transaction<'_, Postgres>,
    ticket: &Ticket,
    scanned_at: DateTime<Utc>,
    scanner_id: Uuid,
) -> ApiResult<()> {
    sqlx::query(
        r#"
        UPDATE tickets
        SET status = 'attended',
            scanned_at = $2,
            scanned_by = $3,
            updated_at = now()
        WHERE id = $1
          AND (status = 'registered' OR (status = 'attended' AND scanned_at > $2))
        "#,
    )
    .bind(ticket.id)
    .bind(scanned_at)
    .bind(scanner_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn normalize_device_id(device_id: Option<&str>) -> String {
    device_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.replace('\0', "").chars().take(128).collect())
        .unwrap_or_else(|| "unknown-device".to_string())
}
