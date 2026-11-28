pub mod auth;
pub mod config;
pub mod error;
pub mod extract;
pub mod models;
pub mod routes;
pub mod services;
pub mod state;
pub mod workers;

use axum::Router;
use axum::extract::Request;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tower_http::cors::CorsLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

use crate::state::AppState;

pub fn app(state: AppState) -> Router {
    let cors = cors_layer(&state);

    Router::new()
        .merge(routes::health::router())
        .nest("/api/v1", routes::api_router())
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .layer(middleware::from_fn(envelope_routing_errors))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .with_state(state)
}

/// Axum's built-in 404/405 responses have empty bodies. Replace only those
/// responses with the standard API error envelope, preserving headers such as
/// `Allow` and `x-request-id`.
async fn envelope_routing_errors(request: Request, next: Next) -> Response {
    let response = next.run(request).await;
    let status = response.status();
    if !matches!(
        status,
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
    ) || response.headers().contains_key(CONTENT_TYPE)
    {
        return response;
    }

    let (code, message) = if status == StatusCode::METHOD_NOT_ALLOWED {
        ("method_not_allowed", "Method not allowed for this route")
    } else {
        ("not_found", "Route not found")
    };
    let (mut parts, _) = response.into_parts();
    let body = json!({ "error": { "code": code, "message": message } });
    let mut replacement = axum::Json(body).into_response();
    parts
        .headers
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    *replacement.headers_mut() = parts.headers;
    *replacement.status_mut() = status;
    replacement
}

fn cors_layer(state: &AppState) -> CorsLayer {
    let allowed_headers = vec![
        AUTHORIZATION,
        CONTENT_TYPE,
        axum::http::HeaderName::from_static("x-request-id"),
    ];

    if state.config.cors_origins.iter().any(|origin| origin == "*") {
        return CorsLayer::new()
            .allow_origin(tower_http::cors::Any)
            .allow_methods([
                Method::GET,
                Method::POST,
                Method::PATCH,
                Method::PUT,
                Method::DELETE,
                Method::OPTIONS,
            ])
            .allow_headers(allowed_headers);
    }

    let origins: Vec<HeaderValue> = state
        .config
        .cors_origins
        .iter()
        .filter_map(|origin| origin.parse().ok())
        .collect();

    CorsLayer::new()
        .allow_origin(origins)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(allowed_headers)
}
