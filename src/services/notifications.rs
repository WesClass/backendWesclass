use std::collections::HashMap;

use chrono::{FixedOffset, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};

use crate::models::{Event, Notification, PushToken, RiskLevel};
use crate::services::fcm::{FcmClient, FcmOutcome};

const KST_OFFSET_SECS: i32 = 9 * 3_600;

fn kst() -> FixedOffset {
    FixedOffset::east_opt(KST_OFFSET_SECS).expect("KST offset is valid")
}

pub fn format_event_time(time: chrono::DateTime<Utc>) -> String {
    time.with_timezone(&kst())
        .format("%Y-%m-%d %H:%M KST")
        .to_string()
}

pub async fn enqueue_booking_confirmed(
    conn: &mut PgConnection,
    user_id: uuid::Uuid,
    booking_id: uuid::Uuid,
    event: &Event,
) -> Result<(), sqlx::Error> {
    let title = "Booking confirmed";
    let body = format!(
        "Your spot for \"{}\" on {} is confirmed. Present your QR ticket at the gate.",
        event.title,
        format_event_time(event.starts_at)
    );
    let data = json!({
        "kind": "booking_confirmed",
        "event_id": event.id,
        "booking_id": booking_id,
    });

    sqlx::query(
        r#"
        INSERT INTO notifications (user_id, event_id, kind, title, body, data)
        VALUES ($1, $2, 'booking_confirmed', $3, $4, $5)
        "#,
    )
    .bind(user_id)
    .bind(event.id)
    .bind(title)
    .bind(body)
    .bind(data)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn enqueue_booking_cancelled(
    conn: &mut PgConnection,
    user_id: uuid::Uuid,
    event: &Event,
) -> Result<(), sqlx::Error> {
    let title = "Booking cancelled";
    let body = format!(
        "Your booking for \"{}\" on {} has been cancelled.",
        event.title,
        format_event_time(event.starts_at)
    );
    let data = json!({ "kind": "booking_cancelled", "event_id": event.id });

    sqlx::query(
        r#"
        INSERT INTO notifications (user_id, event_id, kind, title, body, data)
        VALUES ($1, $2, 'booking_cancelled', $3, $4, $5)
        "#,
    )
    .bind(user_id)
    .bind(event.id)
    .bind(title)
    .bind(body)
    .bind(data)
    .execute(conn)
    .await?;
    Ok(())
}

/// Creates one notification per attendee holding an active booking.
/// The bookings are cancelled in the same CTE so the two operations cannot drift.
pub async fn enqueue_event_cancelled(
    conn: &mut PgConnection,
    event: &Event,
    reason: &str,
) -> Result<u64, sqlx::Error> {
    let title = format!("Event cancelled: {}", event.title);
    let body = format!(
        "\"{}\" on {} has been cancelled. Reason: {}. Your booking has been cancelled; any simulated payment is marked as refunded.",
        event.title,
        format_event_time(event.starts_at),
        reason
    );
    let data = json!({
        "kind": "event_cancelled",
        "event_id": event.id,
        "reason": reason,
    });

    let result = sqlx::query(
        r#"
        WITH cancelled AS (
            UPDATE bookings
            SET status = 'cancelled',
                cancelled_at = now(),
                payment_status = CASE
                    WHEN payment_status = 'simulated_paid' THEN 'simulated_refunded'
                    ELSE payment_status
                END,
                updated_at = now()
            WHERE event_id = $1 AND status <> 'cancelled'
            RETURNING user_id
        )
        INSERT INTO notifications (user_id, event_id, kind, title, body, data)
        SELECT user_id, $1, 'event_cancelled', $2, $3, $4 FROM cancelled
        "#,
    )
    .bind(event.id)
    .bind(title)
    .bind(body)
    .bind(data)
    .execute(&mut *conn)
    .await?;

    sqlx::query(
        r#"
        UPDATE tickets
        SET status = 'cancelled', updated_at = now()
        WHERE event_id = $1 AND status <> 'cancelled'
        "#,
    )
    .bind(event.id)
    .execute(&mut *conn)
    .await?;

    Ok(result.rows_affected())
}

pub async fn enqueue_event_updated(
    conn: &mut PgConnection,
    event: &Event,
) -> Result<u64, sqlx::Error> {
    let title = format!("Event updated: {}", event.title);
    let body = format!(
        "\"{}\" has new details. Check the app for the updated time and venue.",
        event.title
    );
    let data = json!({ "kind": "event_updated", "event_id": event.id });

    let result = sqlx::query(
        r#"
        INSERT INTO notifications (user_id, event_id, kind, title, body, data)
        SELECT DISTINCT b.user_id, $1, 'event_updated', $2, $3, $4
        FROM bookings b
        WHERE b.event_id = $1 AND b.status IN ('confirmed', 'checked_in')
        "#,
    )
    .bind(event.id)
    .bind(title)
    .bind(body)
    .bind(data)
    .execute(conn)
    .await?;
    Ok(result.rows_affected())
}

pub async fn enqueue_weather_alert(
    conn: &mut PgConnection,
    event: &Event,
    risk: RiskLevel,
    summary: &str,
) -> Result<u64, sqlx::Error> {
    let title = format!("Weather alert: {}", event.title);
    let body = format!(
        "{} — plan ahead for \"{}\" on {}.",
        summary,
        event.title,
        format_event_time(event.starts_at)
    );
    let data = json!({
        "kind": "weather_alert",
        "event_id": event.id,
        "risk": risk,
    });

    let result = sqlx::query(
        r#"
        INSERT INTO notifications (user_id, event_id, kind, title, body, data)
        SELECT DISTINCT b.user_id, $1, 'weather_alert', $2, $3, $4
        FROM bookings b
        WHERE b.event_id = $1
          AND b.status IN ('confirmed', 'checked_in')
          AND NOT EXISTS (
              SELECT 1 FROM notifications n
              WHERE n.user_id = b.user_id
                AND n.event_id = $1
                AND n.kind = 'weather_alert'
                AND n.created_at > now() - interval '12 hours'
          )
        "#,
    )
    .bind(event.id)
    .bind(title)
    .bind(body)
    .bind(data)
    .execute(conn)
    .await?;
    Ok(result.rows_affected())
}

pub async fn list_for_user(
    pool: &PgPool,
    user_id: uuid::Uuid,
    unread_only: bool,
    limit: i64,
) -> Result<Vec<Notification>, sqlx::Error> {
    sqlx::query_as::<_, Notification>(
        r#"
        SELECT * FROM notifications
        WHERE user_id = $1 AND ($2 = FALSE OR read_at IS NULL)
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

pub async fn unread_count(pool: &PgPool, user_id: uuid::Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE user_id = $1 AND read_at IS NULL")
        .bind(user_id)
        .fetch_one(pool)
        .await
}

pub async fn mark_read(
    pool: &PgPool,
    user_id: uuid::Uuid,
    notification_id: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let result =
        sqlx::query("UPDATE notifications SET read_at = now() WHERE id = $1 AND user_id = $2")
            .bind(notification_id)
            .bind(user_id)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() > 0)
}

/// Claims up to 50 pending notifications and pushes them through FCM.
/// Without FCM configuration, rows are marked `skipped` but stay visible in the in-app inbox.
pub async fn dispatch_pending(pool: &PgPool, fcm: Option<&FcmClient>) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await?;
    let notifications = sqlx::query_as::<_, Notification>(
        r#"
        SELECT * FROM notifications
        WHERE push_status = 'pending'
        ORDER BY created_at ASC
        LIMIT 50
        FOR UPDATE SKIP LOCKED
        "#,
    )
    .fetch_all(&mut *tx)
    .await?;

    if notifications.is_empty() {
        tx.commit().await?;
        return Ok(0);
    }

    let mut processed = 0_usize;
    for notification in &notifications {
        if fcm.is_none() {
            sqlx::query(
                r#"
                UPDATE notifications
                SET push_status = 'skipped', push_attempts = push_attempts + 1,
                    push_error = 'FCM is not configured'
                WHERE id = $1
                "#,
            )
            .bind(notification.id)
            .execute(&mut *tx)
            .await?;
            processed += 1;
            continue;
        }

        let tokens = sqlx::query_as::<_, PushToken>(
            r#"
            SELECT id, user_id, token, platform, is_active
            FROM push_tokens
            WHERE user_id = $1 AND is_active = TRUE
            "#,
        )
        .bind(notification.user_id)
        .fetch_all(&mut *tx)
        .await?;

        if tokens.is_empty() {
            sqlx::query(
                r#"
                UPDATE notifications
                SET push_status = 'skipped', push_attempts = push_attempts + 1,
                    push_error = 'No active device tokens'
                WHERE id = $1
                "#,
            )
            .bind(notification.id)
            .execute(&mut *tx)
            .await?;
            processed += 1;
            continue;
        }

        let mut data = HashMap::new();
        if let Some(object) = notification.data.as_object() {
            for (key, value) in object {
                let value = match value {
                    Value::String(string) => string.clone(),
                    other => other.to_string(),
                };
                data.insert(key.clone(), value);
            }
        }
        data.insert("notification_id".to_string(), notification.id.to_string());
        if let Ok(kind) = serde_json::to_value(notification.kind)
            && let Some(kind) = kind.as_str()
        {
            data.insert("kind".to_string(), kind.to_string());
        }

        let mut any_sent = false;
        let mut last_error: Option<String> = None;
        for token in &tokens {
            match fcm
                .expect("checked above")
                .send(&token.token, &notification.title, &notification.body, &data)
                .await
            {
                FcmOutcome::Sent => any_sent = true,
                FcmOutcome::Unregistered => {
                    sqlx::query("UPDATE push_tokens SET is_active = FALSE WHERE id = $1")
                        .bind(token.id)
                        .execute(&mut *tx)
                        .await?;
                    last_error = Some("Device token is no longer registered".to_string());
                }
                FcmOutcome::Failed(error) => {
                    last_error = Some(error);
                }
            }
        }

        let (status, error) = if any_sent {
            ("sent", None)
        } else {
            (
                "failed",
                Some(
                    last_error
                        .unwrap_or_else(|| "Push delivery failed".to_string())
                        .chars()
                        .take(1_000)
                        .collect::<String>(),
                ),
            )
        };

        sqlx::query(
            r#"
            UPDATE notifications
            SET push_status = $2, push_attempts = push_attempts + 1, push_error = $3
            WHERE id = $1
            "#,
        )
        .bind(notification.id)
        .bind(status)
        .bind(error)
        .execute(&mut *tx)
        .await?;
        processed += 1;
    }

    tx.commit().await?;
    Ok(processed)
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
