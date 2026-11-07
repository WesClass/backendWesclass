use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval};

use crate::services::notifications;
use crate::services::seoul::SeoulClient;
use crate::services::weather;
use crate::state::AppState;

pub fn spawn(state: AppState) {
    if !state.config.run_workers {
        tracing::info!("background workers are disabled (RUN_WORKERS=false)");
        return;
    }

    tokio::spawn(seoul_sync_loop(state.clone()));
    tokio::spawn(weather_loop(state.clone()));
    tokio::spawn(notification_loop(state));
}

async fn seoul_sync_loop(state: AppState) {
    let Some(key) = state.config.seoul_api_key.clone() else {
        tracing::warn!("SEOUL_OPEN_API_KEY is not set; automatic Seoul event sync is disabled");
        return;
    };

    let client = SeoulClient::new(state.http.clone(), state.config.seoul_api_base.clone(), key);
    let mut ticker = interval(state.config.seoul_sync_interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await; // consume the immediate first tick

    tracing::info!(
        interval_secs = state.config.seoul_sync_interval.as_secs(),
        "Seoul sync worker started"
    );
    tokio::time::sleep(Duration::from_secs(15)).await;
    loop {
        match client.sync(&state.db).await {
            Ok(outcome) => tracing::info!(?outcome, "Seoul sync run finished"),
            Err(error) => tracing::error!(error = %error, "Seoul sync run failed"),
        }
        ticker.tick().await;
    }
}

async fn weather_loop(state: AppState) {
    let mut ticker = interval(state.config.weather_refresh_interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ticker.tick().await;

    tracing::info!(
        interval_secs = state.config.weather_refresh_interval.as_secs(),
        "weather refresh worker started"
    );
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        match weather::refresh_due(&state.db, &state.http, &state.config.open_meteo_base).await {
            Ok(refreshed) => {
                if refreshed > 0 {
                    tracing::info!(refreshed, "weather snapshots refreshed");
                }
            }
            Err(error) => tracing::error!(error = %error, "weather refresh run failed"),
        }
        ticker.tick().await;
    }
}

async fn notification_loop(state: AppState) {
    let mut ticker = interval(state.config.notification_interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    tracing::info!(
        interval_secs = state.config.notification_interval.as_secs(),
        fcm_configured = state.fcm.is_some(),
        "notification dispatcher started"
    );
    loop {
        ticker.tick().await;
        match notifications::dispatch_pending(&state.db, state.fcm.as_deref()).await {
            Ok(processed) if processed > 0 => {
                tracing::info!(processed, "notification outbox batch processed");
            }
            Ok(_) => {}
            Err(error) => tracing::error!(error = %error, "notification dispatch failed"),
        }
    }
}
