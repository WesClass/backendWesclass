use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Utc};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::{ApiResult, AppError};
use crate::models::{Event, OrganizerSummary, User, WeatherSnapshot};

const KST_OFFSET_SECS: i32 = 9 * 3_600;

pub const EVENT_WITH_STATS_SELECT: &str = r#"
SELECT e.*,
       COALESCE(b.booked_count, 0)::bigint AS booked_count,
       w.risk AS weather_risk
FROM events e
LEFT JOIN (
    SELECT event_id, COUNT(*) AS booked_count
    FROM bookings
    WHERE status <> 'cancelled'
    GROUP BY event_id
) b ON b.event_id = e.id
LEFT JOIN weather_snapshots w ON w.event_id = e.id
"#;

pub fn pagination(page: Option<i64>, per_page: Option<i64>) -> (i64, i64) {
    let page = page.unwrap_or(1).max(1);
    let per_page = per_page.unwrap_or(20).clamp(1, 100);
    (page, per_page)
}

pub fn offset(page: i64, per_page: i64) -> i64 {
    (page - 1) * per_page
}

pub fn parse_filter_datetime(value: &str, end_of_day: bool) -> ApiResult<DateTime<Utc>> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::validation("Date filters cannot be empty"));
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(value) {
        return Ok(parsed.with_timezone(&Utc));
    }
    let kst = FixedOffset::east_opt(KST_OFFSET_SECS).expect("KST offset is valid");
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        let naive = if end_of_day {
            date.and_hms_opt(23, 59, 59)
        } else {
            date.and_hms_opt(0, 0, 0)
        }
        .expect("valid time");
        return kst
            .from_local_datetime(&naive)
            .single()
            .map(|time| time.with_timezone(&Utc))
            .ok_or_else(|| AppError::validation("Invalid date filter"));
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(value, "%Y-%m-%d %H:%M:%S") {
        return kst
            .from_local_datetime(&naive)
            .single()
            .map(|time| time.with_timezone(&Utc))
            .ok_or_else(|| AppError::validation("Invalid date filter"));
    }
    Err(AppError::validation(format!(
        "Invalid date filter {value:?}; use YYYY-MM-DD or RFC 3339"
    )))
}

pub fn trim_required(value: &str, field: &str, max_chars: usize) -> ApiResult<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::validation(format!("{field} is required")));
    }
    if value.chars().count() > max_chars {
        return Err(AppError::validation(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    Ok(value.to_string())
}

pub fn trim_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

pub fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub async fn fetch_event_with_stats(pool: &PgPool, event_id: Uuid) -> ApiResult<Option<Event>> {
    let sql = format!("{EVENT_WITH_STATS_SELECT} WHERE e.id = $1");
    sqlx::query_as::<_, Event>(&sql)
        .bind(event_id)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

pub async fn fetch_event_with_stats_tx(
    tx: &mut Transaction<'_, Postgres>,
    event_id: Uuid,
) -> ApiResult<Option<Event>> {
    let sql = format!("{EVENT_WITH_STATS_SELECT} WHERE e.id = $1");
    sqlx::query_as::<_, Event>(&sql)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(Into::into)
}

pub async fn fetch_organizer(pool: &PgPool, user_id: Uuid) -> ApiResult<Option<OrganizerSummary>> {
    sqlx::query_as::<_, OrganizerSummary>(
        r#"
        SELECT u.id, u.display_name,
               op.organization_name, op.verified
        FROM users u
        LEFT JOIN organizer_profiles op ON op.user_id = u.id
        WHERE u.id = $1
        "#,
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

pub async fn fetch_weather(pool: &PgPool, event_id: Uuid) -> ApiResult<Option<WeatherSnapshot>> {
    sqlx::query_as::<_, WeatherSnapshot>("SELECT * FROM weather_snapshots WHERE event_id = $1")
        .bind(event_id)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

pub async fn load_owned_event(pool: &PgPool, user: &User, event_id: Uuid) -> ApiResult<Event> {
    let event = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = $1")
        .bind(event_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    ensure_owner(user, &event)?;
    Ok(event)
}

pub async fn load_owned_event_for_update(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    event_id: Uuid,
) -> ApiResult<Event> {
    let event = sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = $1 FOR UPDATE")
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    ensure_owner(user, &event)?;
    Ok(event)
}

pub async fn load_event_for_update(
    tx: &mut Transaction<'_, Postgres>,
    event_id: Uuid,
) -> ApiResult<Event> {
    sqlx::query_as::<_, Event>("SELECT * FROM events WHERE id = $1 FOR UPDATE")
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))
}

fn ensure_owner(user: &User, event: &Event) -> ApiResult<()> {
    use crate::models::UserRole;
    if user.role == UserRole::Admin || event.organizer_id == Some(user.id) {
        Ok(())
    } else {
        // Do not reveal whether another organizer owns the event.
        Err(AppError::not_found("Event not found"))
    }
}

pub async fn active_booking_count(
    conn: &mut PgConnection,
    event_id: Uuid,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM bookings WHERE event_id = $1 AND status <> 'cancelled'",
    )
    .bind(event_id)
    .fetch_one(conn)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_date_filters_as_kst() {
        let start = parse_filter_datetime("2026-11-07", false).unwrap();
        assert_eq!(start.to_string(), "2026-11-06 15:00:00 UTC");
        let end = parse_filter_datetime("2026-11-07", true).unwrap();
        assert_eq!(end.to_string(), "2026-11-07 14:59:59 UTC");
    }

    #[test]
    fn parses_rfc3339() {
        let parsed = parse_filter_datetime("2026-11-07T10:00:00Z", false).unwrap();
        assert_eq!(parsed.to_string(), "2026-11-07 10:00:00 UTC");
    }

    #[test]
    fn escapes_like_wildcards() {
        assert_eq!(escape_like("a%b_c\\d"), "a\\%b\\_c\\\\d");
    }

    #[test]
    fn pagination_is_bounded() {
        assert_eq!(pagination(Some(0), Some(999)), (1, 100));
        assert_eq!(pagination(None, None), (1, 20));
        assert_eq!(pagination(Some(3), Some(10)), (3, 10));
        assert_eq!(offset(3, 10), 20);
    }
}
