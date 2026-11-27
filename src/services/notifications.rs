use std::collections::HashMap;

use chrono::{FixedOffset, Utc};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::models::{Event, Notification, NotificationType};
use crate::services::fcm::FcmOutcome;
use crate::state::AppState;

const KST_OFFSET_SECS: i32 = 9 * 3_600;

fn kst() -> FixedOffset {
    FixedOffset::east_opt(KST_OFFSET_SECS).expect("KST offset is valid")
}

pub fn format_event_time(time: chrono::DateTime<Utc>) -> String {
    time.with_timezone(&kst())
        .format("%Y-%m-%d %H:%M KST")
        .to_string()
}

pub async fn insert_one(
    conn: &mut PgConnection,
    user_id: Uuid,
    event_id: Option<Uuid>,
    kind: NotificationType,
    title: &str,
    body: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO notifications (user_id, event_id, type, title, body)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(user_id)
    .bind(event_id)
    .bind(kind)
    .bind(title)
    .bind(body)
    .execute(conn)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct NotificationBatch {
    pub user_ids: Vec<Uuid>,
    pub title: String,
    pub body: String,
}

pub async fn create_booking_confirmed(
    conn: &mut PgConnection,
    user_id: Uuid,
    event: &Event,
) -> Result<NotificationBatch, sqlx::Error> {
    let title = "Booking confirmed".to_string();
    let body = format!(
        "Your ticket for \"{}\" on {} is ready. Open the app to show the dynamic QR code.",
        event.title,
        format_event_time(event.start_time)
    );
    insert_one(
        conn,
        user_id,
        Some(event.id),
        NotificationType::BookingConfirmed,
        &title,
        &body,
    )
    .await?;
    Ok(NotificationBatch {
        user_ids: vec![user_id],
        title,
        body,
    })
}

pub async fn create_event_cancelled(
    conn: &mut PgConnection,
    event: &Event,
    reason: &str,
) -> Result<NotificationBatch, sqlx::Error> {
    let title = format!("Event cancelled: {}", event.title);
    let body = format!(
        "\"{}\" on {} has been cancelled. Reason: {}. Tickets have been cancelled and simulated payments refunded.",
        event.title,
        format_event_time(event.start_time),
        reason
    );
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        r#"
        INSERT INTO notifications (user_id, event_id, type, title, body)
        SELECT DISTINCT u.user_id, $1, 'event_cancelled', $2, $3
        FROM (
            SELECT user_id FROM tickets WHERE event_id = $1
            UNION
            SELECT user_id FROM event_interests WHERE event_id = $1
        ) u
        RETURNING user_id
        "#,
    )
    .bind(event.id)
    .bind(&title)
    .bind(&body)
    .fetch_all(&mut *conn)
    .await?;
    Ok(NotificationBatch {
        user_ids: rows.into_iter().map(|(user_id,)| user_id).collect(),
        title,
        body,
    })
}

pub async fn create_event_updated(
    conn: &mut PgConnection,
    event: &Event,
) -> Result<NotificationBatch, sqlx::Error> {
    let title = format!("Event updated: {}", event.title);
    let body = format!(
        "\"{}\" has new details. Check the app for the updated schedule and venue.",
        event.title
    );
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        r#"
        INSERT INTO notifications (user_id, event_id, type, title, body)
        SELECT DISTINCT u.user_id, $1, 'event_updated', $2, $3
        FROM (
            SELECT user_id FROM tickets WHERE event_id = $1
            UNION
            SELECT user_id FROM event_interests WHERE event_id = $1
        ) u
        RETURNING user_id
        "#,
    )
    .bind(event.id)
    .bind(&title)
    .bind(&body)
    .fetch_all(&mut *conn)
    .await?;
    Ok(NotificationBatch {
        user_ids: rows.into_iter().map(|(user_id,)| user_id).collect(),
        title,
        body,
    })
}

pub async fn create_weather_alerts(
    conn: &mut PgConnection,
    event: &Event,
    rain_probability: i16,
    precipitation_mm: f64,
    summary: &str,
) -> Result<NotificationBatch, sqlx::Error> {
    let title = format!("Weather alert: {}", event.title);
    let body = format!(
        "{} ({}% rain, {:.1} mm expected) at {}. {}",
        summary,
        rain_probability,
        precipitation_mm,
        event.venue_name,
        format_event_time(event.start_time)
    );
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        r#"
        INSERT INTO notifications (user_id, event_id, type, title, body)
        SELECT DISTINCT u.user_id, $1, 'weather_alert', $2, $3
        FROM (
            SELECT user_id FROM tickets WHERE event_id = $1 AND status IN ('registered', 'attended')
            UNION
            SELECT user_id FROM event_interests WHERE event_id = $1
        ) u
        WHERE NOT EXISTS (
            SELECT 1 FROM notifications n
            WHERE n.event_id = $1
              AND n.type = 'weather_alert'
              AND n.created_at > now() - interval '12 hours'
        )
        RETURNING user_id
        "#,
    )
    .bind(event.id)
    .bind(&title)
    .bind(&body)
    .fetch_all(&mut *conn)
    .await?;
    Ok(NotificationBatch {
        user_ids: rows.into_iter().map(|(user_id,)| user_id).collect(),
        title,
        body,
    })
}

pub async fn list_for_user(
    pool: &PgPool,
    user_id: Uuid,
    unread_only: bool,
    limit: i64,
) -> Result<Vec<Notification>, sqlx::Error> {
    sqlx::query_as::<_, Notification>(
        r#"
        SELECT * FROM notifications
        WHERE user_id = $1 AND ($2 = FALSE OR is_read = FALSE)
        ORDER BY created_at DESC
        LIMIT $3
        "#,
    )
    .bind(user_id)
    .bind(unread_only)
    .bind(limit.clamp(1, 200))
    .fetch_all(pool)
    .await
}

pub async fn unread_count(pool: &PgPool, user_id: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE user_id = $1 AND is_read = FALSE")
        .bind(user_id)
        .fetch_one(pool)
        .await
}

pub async fn mark_read(
    pool: &PgPool,
    user_id: Uuid,
    notification_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let result =
        sqlx::query("UPDATE notifications SET is_read = TRUE WHERE id = $1 AND user_id = $2")
            .bind(notification_id)
            .bind(user_id)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() > 0)
}

/// Best-effort FCM push after the notification rows are committed.
/// The database is the source of truth; push failures never roll back inbox rows.
pub fn spawn_push(
    state: AppState,
    batch: NotificationBatch,
    kind: &'static str,
    event_id: Option<Uuid>,
) {
    if batch.user_ids.is_empty() || state.fcm.is_none() {
        return;
    }
    tokio::spawn(async move {
        if let Err(error) = push_users(
            &state,
            &batch.user_ids,
            kind,
            event_id,
            &batch.title,
            &batch.body,
        )
        .await
        {
            tracing::error!(error = %error, "FCM push failed");
        }
    });
}

async fn push_users(
    state: &AppState,
    user_ids: &[Uuid],
    kind: &str,
    event_id: Option<Uuid>,
    title: &str,
    body: &str,
) -> anyhow::Result<()> {
    let Some(fcm) = state.fcm.as_ref() else {
        return Ok(());
    };

    let tokens: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, fcm_token FROM device_tokens WHERE user_id = ANY($1)")
            .bind(user_ids)
            .fetch_all(&state.db)
            .await?;
    if tokens.is_empty() {
        return Ok(());
    }

    let mut data = HashMap::new();
    data.insert("kind".to_string(), kind.to_string());
    if let Some(event_id) = event_id {
        data.insert("event_id".to_string(), event_id.to_string());
    }

    for (token_id, token) in tokens {
        match fcm.send(&token, title, body, &data).await {
            FcmOutcome::Sent => {}
            FcmOutcome::Unregistered => {
                sqlx::query("DELETE FROM device_tokens WHERE id = $1")
                    .bind(token_id)
                    .execute(&state.db)
                    .await?;
            }
            FcmOutcome::Failed(error) => {
                tracing::warn!(token_id = %token_id, error = %error, "FCM delivery failed");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn formats_event_time_in_kst() {
        let utc = Utc.with_ymd_and_hms(2026, 11, 7, 10, 0, 0).unwrap();
        assert_eq!(format_event_time(utc), "2026-11-07 19:00 KST");
    }
}
