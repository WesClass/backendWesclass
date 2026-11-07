use axum::Router;
use axum::body::Body;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Request, StatusCode};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use wesclass_backend::app;
use wesclass_backend::config::Config;
use wesclass_backend::state::AppState;

fn test_state(pool: PgPool) -> AppState {
    AppState::new(Config::for_test(), pool).expect("test app state")
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => builder
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .expect("valid request"),
        None => builder.body(Body::empty()).expect("valid request"),
    };

    let response = router
        .clone()
        .oneshot(request)
        .await
        .expect("router response");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("response body")
        .to_bytes();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).expect("JSON response")
    };
    (status, body)
}

async fn dev_login(router: &Router, email: &str, role: &str) -> String {
    let (status, body) = call(
        router,
        "POST",
        "/api/v1/auth/dev",
        None,
        Some(json!({
            "email": email,
            "display_name": format!("Test {role}"),
            "role": role
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "dev login failed: {body}");
    body["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

async fn create_published_event(router: &Router, organizer_token: &str, capacity: i32) -> String {
    // Starts within the check-in window (opens 12 h before the event) but in the future.
    let starts_at = (Utc::now() + Duration::hours(1)).to_rfc3339();
    let ends_at = (Utc::now() + Duration::hours(3)).to_rfc3339();

    let (status, body) = call(
        router,
        "POST",
        "/api/v1/organizer/events",
        Some(organizer_token),
        Some(json!({
            "title": "Integration Test Event",
            "description": "Created by tests",
            "category": "Music",
            "venue_name": "Seoul Plaza",
            "address": "Seoul Plaza, Jung-gu",
            "district": "Jung-gu",
            "latitude": 37.5663,
            "longitude": 126.9779,
            "starts_at": starts_at,
            "ends_at": ends_at,
            "is_free": true,
            "price_krw": 0,
            "capacity": capacity
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "event creation failed: {body}");
    let event_id = body["id"].as_str().expect("event id").to_string();

    let (status, body) = call(
        router,
        "POST",
        &format!("/api/v1/organizer/events/{event_id}/publish"),
        Some(organizer_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "publish failed: {body}");
    event_id
}

async fn assign_handler(router: &Router, organizer_token: &str, event_id: &str, email: &str) {
    let (status, body) = call(
        router,
        "POST",
        &format!("/api/v1/organizer/events/{event_id}/handlers"),
        Some(organizer_token),
        Some(json!({ "email": email, "gate_id": "gate-A" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "assignment failed: {body}");
}

async fn book_event(router: &Router, user_token: &str, event_id: &str) -> Value {
    let (status, body) = call(
        router,
        "POST",
        &format!("/api/v1/events/{event_id}/bookings"),
        Some(user_token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "booking failed: {body}");
    body
}

async fn issue_qr(router: &Router, user_token: &str, ticket_id: &str) -> String {
    let (status, body) = call(
        router,
        "GET",
        &format!("/api/v1/me/tickets/{ticket_id}/qr?ttl=120"),
        Some(user_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "QR issue failed: {body}");
    body["token"].as_str().expect("QR token").to_string()
}

#[sqlx::test(migrations = "./migrations")]
async fn full_booking_and_gate_flow(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer@test.dev", "organizer").await;
    let user = dev_login(&router, "user@test.dev", "user").await;
    let handler = dev_login(&router, "handler@test.dev", "handler").await;

    let event_id = create_published_event(&router, &organizer, 25).await;
    assign_handler(&router, &organizer, &event_id, "handler@test.dev").await;

    let booking = book_event(&router, &user, &event_id).await;
    assert_eq!(booking["status"], "confirmed");
    assert_eq!(booking["ticket"]["status"], "active");
    let ticket_id = booking["ticket"]["id"].as_str().unwrap();

    let qr_token = issue_qr(&router, &user, ticket_id).await;

    let (status, config) = call(
        &router,
        "GET",
        &format!("/api/v1/gate/events/{event_id}/config"),
        Some(&handler),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config["qr"]["algorithm"], "Ed25519");
    assert_eq!(config["offline"]["supported"], true);

    let (status, check_in) = call(
        &router,
        "POST",
        &format!("/api/v1/gate/events/{event_id}/check-in"),
        Some(&handler),
        Some(json!({ "qr_token": qr_token, "device_id": "test-device" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "check-in failed: {check_in}");
    assert_eq!(check_in["result"], "accepted");

    // Replaying the same signed token as an offline scan must be a duplicate, not a second entry.
    let (status, sync) = call(
        &router,
        "POST",
        &format!("/api/v1/gate/events/{event_id}/scans/sync"),
        Some(&handler),
        Some(json!({
            "device_id": "test-device",
            "scans": [{
                "client_scan_id": "offline-1",
                "qr_token": qr_token,
                "scanned_at": Utc::now().to_rfc3339(),
                "gate_id": "gate-A"
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "sync failed: {sync}");
    assert_eq!(sync["synced"], 1);
    assert_eq!(sync["results"][0]["result"], "duplicate");

    // Retrying the exact same client_scan_id is idempotent.
    let (status, replay) = call(
        &router,
        "POST",
        &format!("/api/v1/gate/events/{event_id}/scans/sync"),
        Some(&handler),
        Some(json!({
            "scans": [{
                "client_scan_id": "offline-1",
                "qr_token": qr_token,
                "scanned_at": Utc::now().to_rfc3339()
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["results"][0]["result"], "duplicate");

    let (status, stats) = call(
        &router,
        "GET",
        &format!("/api/v1/gate/events/{event_id}/stats"),
        Some(&handler),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["checked_in"], 1);
    assert_eq!(stats["total_attendees"], 1);

    let (status, cancellation) = call(
        &router,
        "POST",
        &format!("/api/v1/organizer/events/{event_id}/cancel"),
        Some(&organizer),
        Some(json!({ "reason": "Weather emergency" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cancel failed: {cancellation}");
    assert_eq!(cancellation["status"], "cancelled");

    let (status, notifications) = call(
        &router,
        "GET",
        "/api/v1/me/notifications",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let kinds = notifications["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["kind"].as_str())
        .collect::<Vec<_>>();
    assert!(kinds.contains(&"booking_confirmed"));
    assert!(kinds.contains(&"event_cancelled"));
}

#[sqlx::test(migrations = "./migrations")]
async fn duplicate_booking_is_rejected(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer2@test.dev", "organizer").await;
    let user = dev_login(&router, "user2@test.dev", "user").await;
    let event_id = create_published_event(&router, &organizer, 10).await;

    book_event(&router, &user, &event_id).await;
    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/bookings"),
        Some(&user),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "expected 409, got {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn capacity_is_enforced_under_lock(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer3@test.dev", "organizer").await;
    let user_a = dev_login(&router, "user3a@test.dev", "user").await;
    let user_b = dev_login(&router, "user3b@test.dev", "user").await;
    let event_id = create_published_event(&router, &organizer, 1).await;

    book_event(&router, &user_a, &event_id).await;
    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/bookings"),
        Some(&user_b),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "conflict");
}

#[sqlx::test(migrations = "./migrations")]
async fn tampered_qr_is_recorded_as_invalid(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer4@test.dev", "organizer").await;
    let user = dev_login(&router, "user4@test.dev", "user").await;
    let handler = dev_login(&router, "handler4@test.dev", "handler").await;
    let event_id = create_published_event(&router, &organizer, 10).await;
    assign_handler(&router, &organizer, &event_id, "handler4@test.dev").await;

    let booking = book_event(&router, &user, &event_id).await;
    let qr = issue_qr(&router, &user, booking["ticket"]["id"].as_str().unwrap()).await;
    let mut tampered = qr.into_bytes();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).unwrap();

    let (status, check_in) = call(
        &router,
        "POST",
        &format!("/api/v1/gate/events/{event_id}/check-in"),
        Some(&handler),
        Some(json!({ "qr_token": tampered })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(check_in["result"], "invalid");

    let (status, stats) = call(
        &router,
        "GET",
        &format!("/api/v1/gate/events/{event_id}/stats"),
        Some(&handler),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["checked_in"], 0);
    assert_eq!(stats["scans_last_hour"], 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn role_guard_blocks_visitors(pool: PgPool) {
    let router = app(test_state(pool));
    let user = dev_login(&router, "visitor@test.dev", "user").await;

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/events",
        Some(&user),
        Some(json!({
            "title": "Should fail",
            "venue_name": "Nowhere",
            "address": "Nowhere",
            "starts_at": (Utc::now() + Duration::days(1)).to_rfc3339()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn unassigned_handler_cannot_scan(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer5@test.dev", "organizer").await;
    let user = dev_login(&router, "user5@test.dev", "user").await;
    let handler = dev_login(&router, "handler5@test.dev", "handler").await;
    let event_id = create_published_event(&router, &organizer, 10).await;
    let booking = book_event(&router, &user, &event_id).await;
    let qr = issue_qr(&router, &user, booking["ticket"]["id"].as_str().unwrap()).await;

    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/gate/events/{event_id}/check-in"),
        Some(&handler),
        Some(json!({ "qr_token": qr })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn check_in_outside_event_window_is_rejected(pool: PgPool) {
    let router = app(test_state(pool.clone()));
    let organizer = dev_login(&router, "organizer7@test.dev", "organizer").await;
    let user = dev_login(&router, "user7@test.dev", "user").await;
    let handler = dev_login(&router, "handler7@test.dev", "handler").await;
    let event_id = create_published_event(&router, &organizer, 10).await;
    assign_handler(&router, &organizer, &event_id, "handler7@test.dev").await;
    let booking = book_event(&router, &user, &event_id).await;
    let qr = issue_qr(&router, &user, booking["ticket"]["id"].as_str().unwrap()).await;

    let event_uuid = uuid::Uuid::parse_str(&event_id).unwrap();
    sqlx::query(
        "UPDATE events SET starts_at = now() + interval '3 days', ends_at = now() + interval '3 days 2 hours' WHERE id = $1",
    )
    .bind(event_uuid)
    .execute(&pool)
    .await
    .unwrap();

    let (status, check_in) = call(
        &router,
        "POST",
        &format!("/api/v1/gate/events/{event_id}/check-in"),
        Some(&handler),
        Some(json!({ "qr_token": qr })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(check_in["result"], "rejected");
    assert_eq!(check_in["reason"], "Outside the event check-in window");
}

#[sqlx::test(migrations = "./migrations")]
async fn notification_outbox_is_skipped_without_fcm(pool: PgPool) {
    let router = app(test_state(pool.clone()));
    let organizer = dev_login(&router, "organizer6@test.dev", "organizer").await;
    let user = dev_login(&router, "user6@test.dev", "user").await;
    let event_id = create_published_event(&router, &organizer, 10).await;
    book_event(&router, &user, &event_id).await;

    let user_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind("user6@test.dev")
        .fetch_one(&pool)
        .await
        .unwrap();

    let processed = wesclass_backend::services::notifications::dispatch_pending(&pool, None)
        .await
        .unwrap();
    assert_eq!(processed, 1);

    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind::text, push_status::text FROM notifications WHERE user_id = $1",
    )
    .bind(user_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        rows.iter()
            .any(|(kind, status)| { kind == "booking_confirmed" && status == "skipped" })
    );

    // The in-app inbox remains available even when push is not configured.
    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/me/notifications",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn firebase_login_reports_missing_configuration(pool: PgPool) {
    let router = app(test_state(pool));
    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/auth/firebase",
        None,
        Some(json!({ "id_token": "irrelevant" })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "service_unavailable");
}

#[sqlx::test(migrations = "./migrations")]
async fn dev_admin_requires_allowlist(pool: PgPool) {
    let router = app(test_state(pool));
    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/auth/dev",
        None,
        Some(json!({
            "email": "not-admin@test.dev",
            "display_name": "Not Admin",
            "role": "admin"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected: {body}");
}
