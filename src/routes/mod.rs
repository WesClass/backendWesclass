pub mod admin;
pub mod auth;
pub mod bookings;
pub mod events;
pub mod geo;
pub mod health;
pub mod helpers;
pub mod me;
pub mod organizer;
pub mod ticketing;

use axum::Router;

use crate::state::AppState;

pub fn api_router() -> Router<AppState> {
    Router::new()
        .merge(auth::router())
        .merge(events::router())
        .merge(bookings::router())
        .merge(me::router())
        .merge(organizer::router())
        .merge(ticketing::router())
        .merge(admin::router())
        .merge(geo::router())
}
