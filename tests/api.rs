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
            "name": format!("Test {role}"),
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

async fn create_event(
    router: &Router,
    organizer_token: &str,
    access_type: &str,
    price: i32,
    capacity: Option<i32>,
) -> Value {
    let starts_at = (Utc::now() + Duration::days(2)).to_rfc3339();
    let ends_at = (Utc::now() + Duration::days(2) + Duration::hours(2)).to_rfc3339();
    let (status, body) = call(
        router,
        "POST",
        "/api/v1/organizer/events",
        Some(organizer_token),
        Some(json!({
            "title": "Integration Test Event",
            "description": "Created by tests",
            "category": "Music",
            "start_time": starts_at,
            "end_time": ends_at,
            "venue_name": "Seoul Plaza",
            "district": "Jung-gu",
            "latitude": 37.5663,
            "longitude": 126.9779,
            "is_outdoor": true,
            "access_type": access_type,
            "price": price,
            "capacity": capacity
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "event creation failed: {body}");
    body
}

async fn book_event(router: &Router, user_token: &str, event_id: &str) -> Value {
    let (status, body) = call(
        router,
        "POST",
        &format!("/api/v1/events/{event_id}/book"),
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
        &format!("/api/v1/me/tickets/{ticket_id}/qr"),
        Some(user_token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "QR issue failed: {body}");
    body["token"].as_str().expect("QR token").to_string()
}

#[sqlx::test(migrations = "./migrations")]
async fn full_booking_and_ticketing_flow(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee@test.dev", "attendee").await;
    let ticketing = dev_login(&router, "gate@test.dev", "ticketing").await;

    let event = create_event(&router, &organizer, "free_booking", 0, Some(25)).await;
    assert_eq!(event["status"], "published");
    assert_eq!(event["access_type"], "free_booking");
    let event_id = event["id"].as_str().unwrap();

    let booking = book_event(&router, &attendee, event_id).await;
    assert_eq!(booking["status"], "registered");
    let ticket_id = booking["id"].as_str().unwrap();
    let qr_token = issue_qr(&router, &attendee, ticket_id).await;

    let (status, manifest) = call(
        &router,
        "GET",
        &format!("/api/v1/ticketing/events/{event_id}/tickets"),
        Some(&ticketing),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "manifest failed: {manifest}");
    assert_eq!(manifest["tickets"][0]["id"], ticket_id);
    assert!(manifest["tickets"][0]["ticket_secret"].is_string());

    let (status, check_in) = call(
        &router,
        "POST",
        &format!("/api/v1/ticketing/events/{event_id}/check-in"),
        Some(&ticketing),
        Some(json!({ "qr_token": qr_token, "device_id": "test-device" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "check-in failed: {check_in}");
    assert_eq!(check_in["result"], "accepted");

    let (status, sync) = call(
        &router,
        "POST",
        &format!("/api/v1/ticketing/events/{event_id}/scans"),
        Some(&ticketing),
        Some(json!({
            "device_id": "test-device",
            "scans": [{
                "client_scan_id": uuid::Uuid::new_v4(),
                "ticket_id": ticket_id,
                "qr_token": qr_token,
                "scanned_at": Utc::now().to_rfc3339()
            }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "sync failed: {sync}");
    assert_eq!(sync["synced"], 1);
    assert_eq!(sync["results"][0]["result"], "duplicate");

    let (status, stats) = call(
        &router,
        "GET",
        &format!("/api/v1/ticketing/events/{event_id}/stats"),
        Some(&ticketing),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["checked_in"], 1);
    assert_eq!(stats["total"], 1);

    let (status, dashboard) = call(
        &router,
        "GET",
        "/api/v1/me/dashboard",
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dashboard["active_tickets"].as_array().unwrap().len(), 0);
    assert_eq!(dashboard["history"].as_array().unwrap().len(), 1);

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
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let kinds = notifications["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["type"].as_str())
        .collect::<Vec<_>>();
    assert!(kinds.contains(&"booking_confirmed"));
    assert!(kinds.contains(&"event_cancelled"));
}

#[sqlx::test(migrations = "./migrations")]
async fn cancel_reason_validation_rejects_nul_and_long_text(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "org-cancel@test.dev", "organizer").await;
    let event = create_event(&router, &organizer, "free_open", 0, None).await;
    let event_id = event["id"].as_str().unwrap();

    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/organizer/events/{event_id}/cancel"),
        Some(&organizer),
        Some(json!({ "reason": "bad\0reason" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "NUL reason: {body}"
    );

    let long_reason = "x".repeat(501);
    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/organizer/events/{event_id}/cancel"),
        Some(&organizer),
        Some(json!({ "reason": long_reason })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "long reason: {body}"
    );

    let (status, body) = call(
        &router,
        "GET",
        &format!("/api/v1/organizer/events/{event_id}"),
        Some(&organizer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "published", "event mutated: {body}");

    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/organizer/events/{event_id}/cancel"),
        Some(&organizer),
        Some(json!({ "reason": "Weather emergency" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid cancel: {body}");
    assert_eq!(body["status"], "cancelled");
}

#[sqlx::test(migrations = "./migrations")]
async fn paid_booking_creates_payment_and_cancel_refunds(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-paid@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-paid@test.dev", "attendee").await;
    let event = create_event(&router, &organizer, "paid", 25_000, Some(5)).await;
    let event_id = event["id"].as_str().unwrap();

    let (status, booking) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/book"),
        Some(&attendee),
        Some(json!({ "payment_method": "simulated_kakaopay" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "paid booking failed: {booking}"
    );
    assert_eq!(booking["payment"]["status"], "success");
    assert_eq!(booking["payment"]["amount"], 25_000);
    assert_eq!(booking["payment"]["method"], "simulated_kakaopay");
    let ticket_id = booking["id"].as_str().unwrap();

    let (status, body) = call(
        &router,
        "DELETE",
        &format!("/api/v1/tickets/{ticket_id}"),
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "cancel failed: {body}");

    let (status, event) = call(
        &router,
        "GET",
        &format!("/api/v1/events/{event_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(event["remaining_capacity"], 5);

    let (status, ticket) = call(&router, "GET", "/api/v1/me/tickets", Some(&attendee), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ticket["data"][0]["status"], "cancelled");
    assert_eq!(ticket["data"][0]["payment"]["status"], "refunded");
}

#[sqlx::test(migrations = "./migrations")]
async fn capacity_and_duplicate_booking_rules(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-cap@test.dev", "organizer").await;
    let attendee_a = dev_login(&router, "attendee-a@test.dev", "attendee").await;
    let attendee_b = dev_login(&router, "attendee-b@test.dev", "attendee").await;
    let event = create_event(&router, &organizer, "free_booking", 0, Some(1)).await;
    let event_id = event["id"].as_str().unwrap();

    book_event(&router, &attendee_a, event_id).await;

    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/book"),
        Some(&attendee_b),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "expected sold out: {body}");

    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/book"),
        Some(&attendee_a),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "expected duplicate: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn free_open_uses_interests_not_tickets(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-open@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-open@test.dev", "attendee").await;
    let event = create_event(&router, &organizer, "free_open", 0, None).await;
    let event_id = event["id"].as_str().unwrap();

    let (status, body) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/book"),
        Some(&attendee),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "free_open booked: {body}");

    let (status, interest) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/interest"),
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "interest failed: {interest}");
    assert_eq!(interest["interested_count"], 1);

    let (status, event) = call(
        &router,
        "GET",
        &format!("/api/v1/events/{event_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(event["interested_count"], 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn booking_events_can_be_saved(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-save@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-save@test.dev", "attendee").await;
    let event = create_event(&router, &organizer, "free_booking", 0, Some(10)).await;
    let event_id = event["id"].as_str().unwrap();

    let (status, interest) = call(
        &router,
        "POST",
        &format!("/api/v1/events/{event_id}/interest"),
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "save failed: {interest}");
    assert_eq!(interest["interested_count"], 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn tampered_qr_is_recorded_as_invalid(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-qr@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-qr@test.dev", "attendee").await;
    let ticketing = dev_login(&router, "gate-qr@test.dev", "ticketing").await;
    let event = create_event(&router, &organizer, "free_booking", 0, Some(10)).await;
    let event_id = event["id"].as_str().unwrap();
    let booking = book_event(&router, &attendee, event_id).await;
    let qr_token = issue_qr(&router, &attendee, booking["id"].as_str().unwrap()).await;
    let mut tampered = qr_token.into_bytes();
    let last = tampered.len() - 1;
    tampered[last] = if tampered[last] == b'0' { b'1' } else { b'0' };
    let tampered = String::from_utf8(tampered).unwrap();

    let (status, check_in) = call(
        &router,
        "POST",
        &format!("/api/v1/ticketing/events/{event_id}/check-in"),
        Some(&ticketing),
        Some(json!({ "qr_token": tampered })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(check_in["result"], "invalid");

    let (status, stats) = call(
        &router,
        "GET",
        &format!("/api/v1/ticketing/events/{event_id}/stats"),
        Some(&ticketing),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats["checked_in"], 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn role_guard_blocks_attendees_and_other_staff(pool: PgPool) {
    let router = app(test_state(pool));
    let attendee = dev_login(&router, "visitor@test.dev", "attendee").await;

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/events",
        Some(&attendee),
        Some(json!({
            "title": "Should fail",
            "category": "Music",
            "venue_name": "Nowhere",
            "start_time": (Utc::now() + Duration::days(1)).to_rfc3339(),
            "end_time": (Utc::now() + Duration::days(1) + Duration::hours(1)).to_rfc3339(),
            "access_type": "free_open"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected: {body}");

    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/ticketing/events",
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn huge_page_values_are_clamped(pool: PgPool) {
    let router = app(test_state(pool));
    let user = dev_login(&router, "huge-page@test.dev", "attendee").await;

    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/me/tickets?page=9223372036854775807&per_page=100",
        Some(&user),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tickets huge page: {body}");
    assert_eq!(body["data"].as_array().unwrap().len(), 0);

    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/events?page=9223372036854775807&per_page=100",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "events huge page: {body}");
    assert_eq!(body["data"].as_array().unwrap().len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn nul_inputs_are_rejected_and_device_tokens_cannot_be_stolen(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-nul@test.dev", "organizer").await;
    let attendee_a = dev_login(&router, "nul-a@test.dev", "attendee").await;
    let attendee_b = dev_login(&router, "nul-b@test.dev", "attendee").await;

    let (status, body) = call(&router, "GET", "/api/v1/events?q=%00", None, None).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "q NUL: {body}");

    let (status, body) = call(
        &router,
        "PATCH",
        "/api/v1/me",
        Some(&attendee_a),
        Some(json!({ "name": "bad\0name" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "name NUL: {body}");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/events",
        Some(&organizer),
        Some(json!({
            "title": "bad\0title",
            "category": "Test",
            "start_time": (Utc::now() + Duration::days(1)).to_rfc3339(),
            "end_time": (Utc::now() + Duration::days(1) + Duration::hours(1)).to_rfc3339(),
            "venue_name": "Seoul Plaza",
            "access_type": "free_open"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "title NUL: {body}"
    );

    let device_token = format!("device-token-{}", uuid::Uuid::new_v4());
    let (status, first) = call(
        &router,
        "POST",
        "/api/v1/me/device-tokens",
        Some(&attendee_a),
        Some(json!({ "fcm_token": device_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register token: {first}");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/me/device-tokens",
        Some(&attendee_b),
        Some(json!({ "fcm_token": device_token })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "token takeover: {body}");

    let (status, _) = call(
        &router,
        "DELETE",
        "/api/v1/me/device-tokens",
        Some(&attendee_a),
        Some(json!({ "fcm_token": device_token })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let event = create_event(&router, &organizer, "free_booking", 0, Some(5)).await;
    let event_id = event["id"].as_str().unwrap();
    let (status, body) = call(
        &router,
        "GET",
        &format!("/api/v1/organizer/events/{event_id}"),
        Some(&attendee_a),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "organizer event as attendee: {body}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn unknown_routes_and_methods_use_the_error_envelope(pool: PgPool) {
    let router = app(test_state(pool));

    let (status, body) = call(&router, "GET", "/api/v1/nope", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");

    let (status, body) = call(&router, "GET", "/api/v1/events/", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");

    let (status, body) = call(&router, "PUT", "/api/v1/events", None, None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(body["error"]["code"], "method_not_allowed");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not allowed")
    );

    let (status, body) = call(&router, "GET", "/nope", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], "not_found");

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/v1/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        response
            .headers()
            .get("allow")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .contains("GET")
    );
    assert!(response.headers().contains_key("x-request-id"));

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/nope")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(response.headers().contains_key("x-request-id"));
}

#[sqlx::test(migrations = "./migrations")]
async fn query_filters_are_length_bounded(pool: PgPool) {
    let router = app(test_state(pool));

    for (field, limit) in [("q", 200_usize), ("district", 80), ("category", 80)] {
        let at_limit = "x".repeat(limit);
        let (status, body) = call(
            &router,
            "GET",
            &format!("/api/v1/events?{field}={at_limit}"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{field} at limit: {body}");

        let over_limit = "x".repeat(limit + 1);
        let (status, body) = call(
            &router,
            "GET",
            &format!("/api/v1/events?{field}={over_limit}"),
            None,
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{field} over limit: {body}"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn firebase_login_reports_missing_configuration(pool: PgPool) {
    let router = app(test_state(pool));
    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/auth/sync",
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
            "name": "Not Admin",
            "role": "admin"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "unexpected: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn staff_add_rejects_self_invalid_and_nul_emails(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer_email = "staff-self@test.dev";
    let organizer = dev_login(&router, organizer_email, "organizer").await;
    let attendee = dev_login(&router, "staff-invalid@test.dev", "attendee").await;

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": organizer_email })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "self add: {body}");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "not-an-email" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "bad email: {body}"
    );

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "empty email: {body}"
    );

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "nul@test.dev\0" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "NUL email: {body}"
    );

    // The organizer must retain organizer access after the rejected self-add.
    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/organizer/events",
        Some(&organizer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "organizer demoted: {body}");

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "staff-invalid@test.dev" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "valid staff add: {body}");

    // A ticketing staffer cannot be promoted to organizer through this route.
    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "staff-invalid@test.dev" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "idempotent staff add: {body}");

    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/ticketing/events",
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "staff access missing: {body}");
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_organizer_create_validates_optional_fields(pool: PgPool) {
    let router = app(test_state(pool));
    let admin = dev_login(&router, "admin@test.dev", "admin").await;

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/admin/organizers",
        Some(&admin),
        Some(json!({ "name": "QA Bad Email Org", "support_email": "not-an-email" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "bad email: {body}"
    );

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/admin/organizers",
        Some(&admin),
        Some(json!({ "name": "QA NUL Org", "support_email": "bad\0value" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "NUL email: {body}"
    );

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/admin/organizers",
        Some(&admin),
        Some(json!({ "name": "QA NUL Phone Org", "support_phone": "bad\0phone" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "NUL phone: {body}"
    );

    let long_phone = "1".repeat(41);
    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/admin/organizers",
        Some(&admin),
        Some(json!({ "name": "QA Long Phone Org", "support_phone": long_phone })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "long phone: {body}"
    );

    let (status, body) = call(
        &router,
        "POST",
        "/api/v1/admin/organizers",
        Some(&admin),
        Some(json!({
            "name": "QA Valid Org",
            "support_email": "help@example.com",
            "support_phone": "02-1234-5678",
            "certification_number": "123-45-67890"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "valid organizer: {body}");
    assert_eq!(body["support_email"], "help@example.com");
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_can_assign_organizer_staff(pool: PgPool) {
    let router = app(test_state(pool.clone()));
    let organizer = dev_login(&router, "org-staff@test.dev", "organizer").await;
    let staff = dev_login(&router, "staff-staff@test.dev", "attendee").await;
    let staff_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind("staff-staff@test.dev")
        .fetch_one(&pool)
        .await
        .unwrap();
    let organizer_id: uuid::Uuid =
        sqlx::query_scalar("SELECT organizer_id FROM users WHERE email = $1")
            .bind("org-staff@test.dev")
            .fetch_one(&pool)
            .await
            .unwrap();

    let (status, added) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "staff-staff@test.dev" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "staff add failed: {added}");
    assert_eq!(added["role"], "ticketing");

    let (status, _) = call(
        &router,
        "GET",
        "/api/v1/ticketing/events",
        Some(&staff),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let admin = dev_login(&router, "admin@test.dev", "admin").await;
    let (status, updated) = call(
        &router,
        "PATCH",
        &format!("/api/v1/admin/users/{staff_id}/role"),
        Some(&admin),
        Some(json!({ "role": "organizer", "organizer_id": organizer_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "role update failed: {updated}");
    assert_eq!(updated["role"], "organizer");
}

async fn count_notifications(router: &Router, token: &str, kind: &str) -> usize {
    let (status, body) = call(router, "GET", "/api/v1/me/notifications", Some(token), None).await;
    assert_eq!(status, StatusCode::OK, "notifications failed: {body}");
    body["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == kind)
        .count()
}

#[sqlx::test(migrations = "./migrations")]
async fn event_update_notifies_only_when_details_change(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "org-notify@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-notify@test.dev", "attendee").await;
    let event = create_event(&router, &organizer, "free_booking", 0, Some(10)).await;
    let event_id = event["id"].as_str().unwrap();
    book_event(&router, &attendee, event_id).await;

    // The app re-sends every field on save. Same values plus a new description: no notification.
    let unchanged = json!({
        "title": event["title"],
        "description": "Only the description changed",
        "venue_name": event["venue_name"],
        "district": event["district"],
        "latitude": event["latitude"],
        "longitude": event["longitude"],
        "is_outdoor": event["is_outdoor"],
        "start_time": event["start_time"],
        "end_time": event["end_time"],
        "status": "published"
    });
    let (status, body) = call(
        &router,
        "PATCH",
        &format!("/api/v1/organizer/events/{event_id}"),
        Some(&organizer),
        Some(unchanged),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update failed: {body}");
    assert_eq!(
        count_notifications(&router, &attendee, "event_updated").await,
        0
    );

    let (status, body) = call(
        &router,
        "PATCH",
        &format!("/api/v1/organizer/events/{event_id}"),
        Some(&organizer),
        Some(json!({ "title": "Moved to a new name" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update failed: {body}");
    assert_eq!(
        count_notifications(&router, &attendee, "event_updated").await,
        1
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn geo_search_requires_login_and_server_key(pool: PgPool) {
    let router = app(test_state(pool));
    let (status, _) = call(&router, "GET", "/api/v1/geo/search?q=seoul", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Config::for_test() has no Kakao key, so the search is reported as unavailable.
    let organizer = dev_login(&router, "org-geo@test.dev", "organizer").await;
    let (status, body) = call(
        &router,
        "GET",
        "/api/v1/geo/search?q=seoul",
        Some(&organizer),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "unexpected: {body}"
    );

    let (status, _) = call(
        &router,
        "GET",
        "/api/v1/geo/search?q=%20",
        Some(&organizer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = "./migrations")]
async fn my_tickets_scope_splits_upcoming_and_cancelled(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "org-scope@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-scope@test.dev", "attendee").await;
    let active = create_event(&router, &organizer, "free_booking", 0, Some(10)).await;
    let doomed = create_event(&router, &organizer, "free_booking", 0, Some(10)).await;
    let active_ticket = book_event(&router, &attendee, active["id"].as_str().unwrap()).await;
    let doomed_ticket = book_event(&router, &attendee, doomed["id"].as_str().unwrap()).await;
    let (status, body) = call(
        &router,
        "POST",
        &format!(
            "/api/v1/organizer/events/{}/cancel",
            doomed["id"].as_str().unwrap()
        ),
        Some(&organizer),
        Some(json!({ "reason": "Venue closed" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cancel failed: {body}");

    for (scope, expected) in [
        ("upcoming", Some(&active_ticket["id"])),
        ("cancelled", Some(&doomed_ticket["id"])),
        ("past", None),
    ] {
        let (status, page) = call(
            &router,
            "GET",
            &format!("/api/v1/me/tickets?scope={scope}"),
            Some(&attendee),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{scope}: {page}");
        let ids: Vec<&Value> = page["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| &t["id"])
            .collect();
        match expected {
            Some(id) => assert_eq!(ids, vec![id], "{scope}"),
            None => assert!(ids.is_empty(), "{scope}: {page}"),
        }
        assert_eq!(page["meta"]["total"], ids.len(), "{scope}");
    }

    let (status, _) = call(
        &router,
        "GET",
        "/api/v1/me/tickets?scope=later",
        Some(&attendee),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_user_search_is_admin_only_and_paged(pool: PgPool) {
    let router = app(test_state(pool));
    dev_login(&router, "findme.person@test.dev", "attendee").await;
    let organizer = dev_login(&router, "org-search@test.dev", "organizer").await;
    let admin = dev_login(&router, "admin@test.dev", "admin").await;

    let (status, _) = call(
        &router,
        "GET",
        "/api/v1/admin/users?q=findme",
        Some(&organizer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, page) = call(
        &router,
        "GET",
        "/api/v1/admin/users?q=FINDME",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search failed: {page}");
    let emails: Vec<&str> = page["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|user| user["email"].as_str())
        .collect();
    assert_eq!(emails, vec!["findme.person@test.dev"]);
    assert!(page["data"][0].get("firebase_uid").is_none());

    // LIKE wildcards are matched literally, not as "everything".
    let (status, page) = call(
        &router,
        "GET",
        "/api/v1/admin/users?q=%25%25",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["meta"]["total"], 0);

    let (status, _) = call(
        &router,
        "GET",
        "/api/v1/admin/users?q=f",
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrations = "./migrations")]
async fn added_staff_is_told_and_can_leave(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "org-leave@test.dev", "organizer").await;
    let person = dev_login(&router, "person-leave@test.dev", "attendee").await;

    let (status, _) = call(
        &router,
        "POST",
        "/api/v1/me/leave-organizer",
        Some(&person),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "attendees have nothing to leave"
    );

    let (status, added) = call(
        &router,
        "POST",
        "/api/v1/organizer/staff",
        Some(&organizer),
        Some(json!({ "email": "person-leave@test.dev" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "staff add failed: {added}");
    assert_eq!(count_notifications(&router, &person, "general").await, 1);

    let (status, me) = call(
        &router,
        "POST",
        "/api/v1/me/leave-organizer",
        Some(&person),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "leave failed: {me}");
    assert_eq!(me["role"], "attendee");
    assert!(me["organizer_id"].is_null());

    let (status, staff) = call(
        &router,
        "GET",
        "/api/v1/organizer/staff",
        Some(&organizer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        staff
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["email"] != "person-leave@test.dev")
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_cannot_move_user_between_agencies(pool: PgPool) {
    let router = app(test_state(pool.clone()));
    let admin = dev_login(&router, "admin@test.dev", "admin").await;
    dev_login(&router, "mover@test.dev", "attendee").await;
    let user_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind("mover@test.dev")
        .fetch_one(&pool)
        .await
        .unwrap();

    let mut agencies = Vec::new();
    for name in ["Agency A", "Agency B"] {
        let (status, body) = call(
            &router,
            "POST",
            "/api/v1/admin/organizers",
            Some(&admin),
            Some(json!({ "name": name })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "agency failed: {body}");
        agencies.push(body["id"].as_str().unwrap().to_string());
    }

    let role_uri = format!("/api/v1/admin/users/{user_id}/role");
    let (status, body) = call(
        &router,
        "PATCH",
        &role_uri,
        Some(&admin),
        Some(json!({ "role": "organizer", "organizer_id": agencies[0] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "assign failed: {body}");

    let (status, body) = call(
        &router,
        "PATCH",
        &role_uri,
        Some(&admin),
        Some(json!({ "role": "organizer", "organizer_id": agencies[1] })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "silent move allowed: {body}");
}

async fn put_poster(
    router: &Router,
    token: &str,
    event_id: &str,
    bytes: &'static [u8],
) -> StatusCode {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/api/v1/organizer/events/{event_id}/poster"))
        .header(AUTHORIZATION, format!("Bearer {token}"))
        .header(CONTENT_TYPE, "image/png")
        .body(Body::from(bytes))
        .expect("valid request");
    router
        .clone()
        .oneshot(request)
        .await
        .expect("router response")
        .status()
}

#[sqlx::test(migrations = "./migrations")]
async fn organizer_uploads_and_serves_event_poster(pool: PgPool) {
    let router = app(test_state(pool));
    let organizer = dev_login(&router, "organizer-poster@test.dev", "organizer").await;
    let attendee = dev_login(&router, "attendee-poster@test.dev", "attendee").await;
    let event = create_event(&router, &organizer, "free_open", 0, None).await;
    let event_id = event["id"].as_str().unwrap();
    let png: &'static [u8] = b"\x89PNG\r\n\x1a\nnot-a-full-png-but-has-the-magic";

    assert_eq!(
        put_poster(&router, &attendee, event_id, png).await,
        StatusCode::FORBIDDEN
    );
    assert!(
        put_poster(&router, &organizer, event_id, b"<svg onload=alert(1)>")
            .await
            .is_client_error()
    );
    assert_eq!(
        put_poster(&router, &organizer, event_id, png).await,
        StatusCode::OK
    );

    let (status, event) = call(
        &router,
        "GET",
        &format!("/api/v1/events/{event_id}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let poster_url = event["poster_url"].as_str().expect("poster_url set");
    assert!(poster_url.starts_with(&format!("/api/v1/events/{event_id}/poster?v=")));

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(poster_url)
                .body(Body::empty())
                .expect("valid request"),
        )
        .await
        .expect("router response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], "image/png");
    let served = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(served.as_ref(), png);
}
