use std::collections::HashMap;

use axum::Json;
use axum::extract::State;
use axum::routing::{get, post};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Postgres, Transaction};
use uuid::Uuid;

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::{ApiJson, ApiPath};
use crate::models::{
    BookingStatus, Event, EventBrief, EventStatus, ScanResult, ScanView, TicketStatus, User,
    UserRole,
};
use crate::services::tickets::{CLOCK_SKEW_SECS, QR_ALGORITHM, hash_token};
use crate::state::AppState;

const MAX_BATCH_SIZE: usize = 200;

const SCAN_SELECT: &str = r#"
SELECT id, client_scan_id, ticket_id, event_id, gate_id, device_id,
       scanned_at, synced_at, result, reason, offline
FROM scans
"#;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/gate/events", get(list_gate_events))
        .route("/gate/events/{id}/config", get(get_gate_config))
        .route("/gate/events/{id}/check-in", post(check_in))
        .route("/gate/events/{id}/scans/sync", post(sync_scans))
        .route("/gate/events/{id}/stats", get(get_stats))
}

#[derive(Debug, Serialize)]
struct GateEventView {
    event: EventBrief,
    gate_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
struct QrPolicy {
    algorithm: &'static str,
    key_id: String,
    public_key: String,
    ttl_secs: i64,
    clock_skew_secs: i64,
}

#[derive(Debug, Serialize)]
struct OfflinePolicy {
    supported: bool,
    max_batch_size: usize,
    guidance: &'static str,
}

#[derive(Debug, Serialize)]
struct GateConfig {
    event: EventBrief,
    gate_ids: Vec<String>,
    qr: QrPolicy,
    offline: OfflinePolicy,
    server_time: DateTime<Utc>,
}

fn require_handler(user: &User) -> ApiResult<()> {
    if matches!(user.role, UserRole::Handler | UserRole::Admin) {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "Only event-day handlers can use gate endpoints",
        ))
    }
}

async fn gate_ids_for(state: &AppState, user: &User, event_id: Uuid) -> ApiResult<Vec<String>> {
    require_handler(user)?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events WHERE id = $1)")
        .bind(event_id)
        .fetch_one(&state.db)
        .await?;
    if !exists {
        return Err(AppError::not_found("Event not found"));
    }

    let gate_ids: Vec<String> = sqlx::query_scalar(
        "SELECT gate_id FROM gate_assignments WHERE event_id = $1 AND handler_id = $2 ORDER BY gate_id",
    )
    .bind(event_id)
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;

    if gate_ids.is_empty() {
        if user.role == UserRole::Admin {
            return Ok(vec!["admin".to_string()]);
        }
        return Err(AppError::forbidden(
            "You are not assigned to a gate for this event",
        ));
    }
    Ok(gate_ids)
}

fn resolve_gate_id(user: &User, requested: Option<&str>, allowed: &[String]) -> ApiResult<String> {
    if user.role == UserRole::Admin {
        return Ok(requested
            .map(str::trim)
            .filter(|gate| !gate.is_empty())
            .unwrap_or("admin")
            .to_string());
    }
    match requested.map(str::trim).filter(|gate| !gate.is_empty()) {
        Some(requested) if allowed.iter().any(|gate| gate == requested) => {
            Ok(requested.to_string())
        }
        Some(_) => Err(AppError::forbidden("You are not assigned to that gate")),
        None => Ok(allowed
            .first()
            .cloned()
            .expect("gate_ids_for guarantees at least one gate")),
    }
}

async fn list_gate_events(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<GateEventView>>> {
    require_handler(&user)?;

    if user.role == UserRole::Admin {
        let events = sqlx::query_as::<_, Event>(
            r#"
            SELECT * FROM events
            WHERE status = 'published'
              AND COALESCE(ends_at, starts_at + interval '4 hours') >= now() - interval '1 day'
            ORDER BY starts_at ASC
            LIMIT 200
            "#,
        )
        .fetch_all(&state.db)
        .await?;
        return Ok(Json(
            events
                .iter()
                .map(|event| GateEventView {
                    event: EventBrief::from(event),
                    gate_ids: vec!["admin".to_string()],
                })
                .collect(),
        ));
    }

    let assignments: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT event_id, gate_id FROM gate_assignments WHERE handler_id = $1 ORDER BY gate_id",
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;

    if assignments.is_empty() {
        return Ok(Json(Vec::new()));
    }

    let mut gates: HashMap<Uuid, Vec<String>> = HashMap::new();
    for (event_id, gate_id) in &assignments {
        gates.entry(*event_id).or_default().push(gate_id.clone());
    }
    let event_ids: Vec<Uuid> = gates.keys().copied().collect();
    let events = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = ANY($1)")
        .bind(&event_ids)
        .fetch_all(&state.db)
        .await?;

    let mut views: Vec<GateEventView> = events
        .into_iter()
        .map(|event| GateEventView {
            gate_ids: gates.remove(&event.id).unwrap_or_default(),
            event: EventBrief::from(&event),
        })
        .collect();
    views.sort_by_key(|view| view.event.starts_at);

    Ok(Json(views))
}

async fn get_gate_config(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<GateConfig>> {
    let gate_ids = gate_ids_for(&state, &user, event_id).await?;
    let event = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = $1")
        .bind(event_id)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;

    Ok(Json(GateConfig {
        event: EventBrief::from(&event),
        gate_ids,
        qr: QrPolicy {
            algorithm: QR_ALGORITHM,
            key_id: state.signer.key_id().to_string(),
            public_key: state.signer.public_key_base64(),
            ttl_secs: state.signer.default_ttl_secs(),
            clock_skew_secs: CLOCK_SKEW_SECS,
        },
        offline: OfflinePolicy {
            supported: true,
            max_batch_size: MAX_BATCH_SIZE,
            guidance: "Cache this public key while online. Verify QR signatures and expiry locally, then sync scans when connectivity returns.",
        },
        server_time: Utc::now(),
    }))
}

#[derive(Debug, Deserialize)]
struct CheckInRequest {
    qr_token: String,
    gate_id: Option<String>,
    device_id: Option<String>,
}

async fn check_in(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<CheckInRequest>,
) -> ApiResult<Json<ScanView>> {
    let allowed_gates = gate_ids_for(&state, &user, event_id).await?;
    let gate_id = resolve_gate_id(&user, request.gate_id.as_deref(), &allowed_gates)?;
    let device_id = request
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    let qr_token = request.qr_token.trim();
    if qr_token.is_empty() || qr_token.chars().count() > 4_096 {
        return Err(AppError::validation("A valid qr_token is required"));
    }

    let client_scan_id = format!("online-{}", Uuid::new_v4());
    let mut tx = state.db.begin().await?;
    let scan = process_scan(
        &mut tx,
        &state,
        &user,
        event_id,
        &gate_id,
        device_id.as_deref(),
        &client_scan_id,
        qr_token,
        Utc::now(),
        false,
    )
    .await?;
    tx.commit().await?;

    Ok(Json(scan))
}

#[derive(Debug, Deserialize)]
struct SyncRequest {
    scans: Vec<SyncScan>,
    device_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SyncScan {
    client_scan_id: String,
    qr_token: String,
    scanned_at: DateTime<Utc>,
    gate_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct SyncResponse {
    synced: usize,
    results: Vec<ScanView>,
}

async fn sync_scans(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
    ApiJson(request): ApiJson<SyncRequest>,
) -> ApiResult<Json<SyncResponse>> {
    let allowed_gates = gate_ids_for(&state, &user, event_id).await?;
    if request.scans.is_empty() {
        return Err(AppError::validation("scans cannot be empty"));
    }
    if request.scans.len() > MAX_BATCH_SIZE {
        return Err(AppError::validation(format!(
            "scans cannot contain more than {MAX_BATCH_SIZE} items"
        )));
    }
    let device_id = request
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    let mut tx = state.db.begin().await?;
    let mut results = Vec::with_capacity(request.scans.len());
    for scan in &request.scans {
        let client_scan_id = scan.client_scan_id.trim();
        if client_scan_id.is_empty() || client_scan_id.chars().count() > 128 {
            return Err(AppError::validation(
                "Every scan needs a client_scan_id between 1 and 128 characters",
            ));
        }
        let qr_token = scan.qr_token.trim();
        if qr_token.is_empty() || qr_token.chars().count() > 4_096 {
            return Err(AppError::validation("Every scan needs a valid qr_token"));
        }
        let gate_id = resolve_gate_id(&user, scan.gate_id.as_deref(), &allowed_gates)?;
        // Offline devices may sync hours later; keep the original scan time, but reject
        // obviously forged timestamps (future or older than a week).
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
                &user,
                event_id,
                &gate_id,
                device_id.as_deref(),
                client_scan_id,
                qr_token,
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

#[derive(Debug, FromRow)]
struct ScanTicketRow {
    id: Uuid,
    booking_id: Uuid,
    event_id: Uuid,
    ticket_status: TicketStatus,
    booking_status: BookingStatus,
    event_status: EventStatus,
    event_starts_at: DateTime<Utc>,
    event_ends_at: Option<DateTime<Utc>>,
}

/// Gate check-in opens 12 hours before the event and closes 12 hours after it ends
/// (or 12 hours after a four-hour default window for open-ended events).
const CHECKIN_OPEN_BEFORE_HOURS: i64 = 12;
const CHECKIN_CLOSE_AFTER_HOURS: i64 = 12;

fn within_checkin_window(ticket: &ScanTicketRow, scanned_at: DateTime<Utc>) -> bool {
    let opens_at = ticket.event_starts_at - chrono::Duration::hours(CHECKIN_OPEN_BEFORE_HOURS);
    let closes_at = ticket
        .event_ends_at
        .unwrap_or(ticket.event_starts_at + chrono::Duration::hours(4))
        + chrono::Duration::hours(CHECKIN_CLOSE_AFTER_HOURS);
    scanned_at >= opens_at && scanned_at <= closes_at
}

#[allow(clippy::too_many_arguments)]
async fn process_scan(
    tx: &mut Transaction<'_, Postgres>,
    state: &AppState,
    handler: &User,
    event_id: Uuid,
    gate_id: &str,
    device_id: Option<&str>,
    client_scan_id: &str,
    qr_token: &str,
    scanned_at: DateTime<Utc>,
    offline: bool,
) -> ApiResult<ScanView> {
    let select_sql = format!("{SCAN_SELECT} WHERE client_scan_id = $1");
    if let Some(existing) = sqlx::query_as::<_, ScanView>(&select_sql)
        .bind(client_scan_id)
        .fetch_optional(&mut **tx)
        .await?
    {
        return Ok(existing);
    }

    let qr_hash = hash_token(qr_token);
    let result;
    let mut reason: Option<String> = None;
    let mut ticket_id: Option<Uuid> = None;

    // Verify against the scan time, not sync time: an offline scan is valid if the
    // token was valid when the handler actually scanned it.
    match state.signer.verify(qr_token, scanned_at) {
        Ok(payload) => {
            if payload.eid != event_id {
                result = ScanResult::Rejected;
                reason = Some("Ticket belongs to a different event".to_string());
            } else {
                ticket_id = Some(payload.tid);
                let ticket = sqlx::query_as::<_, ScanTicketRow>(
                    r#"
                    SELECT
                        t.id,
                        t.booking_id,
                        t.event_id,
                        t.status AS ticket_status,
                        b.status AS booking_status,
                        e.status AS event_status,
                        e.starts_at AS event_starts_at,
                        e.ends_at AS event_ends_at
                    FROM tickets t
                    JOIN bookings b ON b.id = t.booking_id
                    JOIN events e ON e.id = t.event_id
                    WHERE t.id = $1
                    "#,
                )
                .bind(payload.tid)
                .fetch_optional(&mut **tx)
                .await?;

                match ticket {
                    None => {
                        result = ScanResult::Rejected;
                        reason = Some("Unknown ticket".to_string());
                    }
                    Some(ticket) if ticket.event_id != event_id => {
                        result = ScanResult::Rejected;
                        reason = Some("Ticket belongs to a different event".to_string());
                    }
                    Some(ticket) if ticket.event_status != EventStatus::Published => {
                        result = ScanResult::Rejected;
                        reason = Some("Event is not active".to_string());
                    }
                    Some(ticket) if !within_checkin_window(&ticket, scanned_at) => {
                        result = ScanResult::Rejected;
                        reason = Some("Outside the event check-in window".to_string());
                    }
                    Some(ticket) if ticket.ticket_status == TicketStatus::CheckedIn => {
                        result = ScanResult::Duplicate;
                        reason = Some("Ticket has already been checked in".to_string());
                    }
                    Some(ticket) if ticket.ticket_status != TicketStatus::Active => {
                        result = ScanResult::Rejected;
                        reason = Some("Ticket is cancelled or revoked".to_string());
                    }
                    Some(ticket) if ticket.booking_status != BookingStatus::Confirmed => {
                        result = ScanResult::Rejected;
                        reason = Some("Booking is not active".to_string());
                    }
                    Some(ticket) => {
                        let updated = sqlx::query(
                            r#"
                            UPDATE tickets
                            SET status = 'checked_in', checked_in_at = $2,
                                checked_in_by = $3, updated_at = now()
                            WHERE id = $1 AND status = 'active'
                            "#,
                        )
                        .bind(ticket.id)
                        .bind(scanned_at)
                        .bind(handler.id)
                        .execute(&mut **tx)
                        .await?;

                        if updated.rows_affected() == 0 {
                            result = ScanResult::Duplicate;
                            reason = Some("Ticket has already been checked in".to_string());
                        } else {
                            sqlx::query(
                                r#"
                                UPDATE bookings
                                SET status = 'checked_in', updated_at = now()
                                WHERE id = $1 AND status = 'confirmed'
                                "#,
                            )
                            .bind(ticket.booking_id)
                            .execute(&mut **tx)
                            .await?;
                            result = ScanResult::Accepted;
                        }
                    }
                }
            }
        }
        Err(error) => {
            result = ScanResult::Invalid;
            reason = Some(error.to_string());
        }
    }

    let insert_sql = r#"
        INSERT INTO scans (
            client_scan_id, ticket_id, event_id, handler_id, gate_id, device_id,
            scanned_at, result, reason, offline, qr_hash
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        RETURNING id, client_scan_id, ticket_id, event_id, gate_id, device_id,
                  scanned_at, synced_at, result, reason, offline
        "#;

    let inserted = sqlx::query_as::<_, ScanView>(insert_sql)
        .bind(client_scan_id)
        .bind(ticket_id)
        .bind(event_id)
        .bind(handler.id)
        .bind(gate_id)
        .bind(device_id)
        .bind(scanned_at)
        .bind(result)
        .bind(&reason)
        .bind(offline)
        .bind(&qr_hash)
        .fetch_one(&mut **tx)
        .await;

    match inserted {
        Ok(scan) => Ok(scan),
        Err(sqlx::Error::Database(db)) if db.is_unique_violation() => {
            let select_sql = format!("{SCAN_SELECT} WHERE client_scan_id = $1");
            sqlx::query_as::<_, ScanView>(&select_sql)
                .bind(client_scan_id)
                .fetch_one(&mut **tx)
                .await
                .map_err(Into::into)
        }
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, FromRow)]
struct Counts {
    total_attendees: i64,
    checked_in: i64,
    remaining: i64,
}

async fn get_stats(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiPath(event_id): ApiPath<Uuid>,
) -> ApiResult<Json<serde_json::Value>> {
    let gate_ids = gate_ids_for(&state, &user, event_id).await?;

    let counts = sqlx::query_as::<_, Counts>(
        r#"
        SELECT
            COUNT(*) FILTER (WHERE b.status <> 'cancelled') AS total_attendees,
            COUNT(*) FILTER (WHERE t.status = 'checked_in') AS checked_in,
            COUNT(*) FILTER (
                WHERE b.status <> 'cancelled'
                  AND (t.status = 'active' OR t.status IS NULL)
            ) AS remaining
        FROM bookings b
        LEFT JOIN tickets t ON t.booking_id = b.id
        WHERE b.event_id = $1
        "#,
    )
    .bind(event_id)
    .fetch_one(&state.db)
    .await?;

    let scans_last_hour: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM scans WHERE event_id = $1 AND synced_at > now() - interval '1 hour'",
    )
    .bind(event_id)
    .fetch_one(&state.db)
    .await?;

    Ok(Json(serde_json::json!({
        "event_id": event_id,
        "gate_ids": gate_ids,
        "total_attendees": counts.total_attendees,
        "checked_in": counts.checked_in,
        "remaining": counts.remaining,
        "scans_last_hour": scans_last_hour,
        "server_time": Utc::now(),
    })))
}
