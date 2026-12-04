use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Utc};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::{ApiResult, AppError};
use crate::models::{Event, Organizer, User, UserRole};

const KST_OFFSET_SECS: i32 = 9 * 3_600;

pub const EVENT_SELECT: &str = r#"
    SELECT
        e.id, e.organizer_id, e.created_by, e.source, e.external_id,
        e.title, e.description, e.category, e.start_time, e.end_time,
        e.venue_name, e.district, e.latitude, e.longitude, e.is_outdoor,
        e.access_type, e.price, e.capacity, e.remaining_capacity,
        e.poster_url, e.homepage_url, e.status,
        e.rain_risk, e.rain_probability,
        CAST(e.precipitation_mm AS DOUBLE PRECISION) AS precipitation_mm,
        e.weather_checked_at, e.created_at, e.updated_at,
        o.name AS organizer_name,
        (SELECT COUNT(*) FROM event_interests i WHERE i.event_id = e.id) AS interested_count
    FROM events e
    JOIN organizers o ON o.id = e.organizer_id
"#;

const MAX_PAGE: i64 = 10_000;

pub fn pagination(page: Option<i64>, per_page: Option<i64>) -> (i64, i64) {
    let page = page.unwrap_or(1).clamp(1, MAX_PAGE);
    let per_page = per_page.unwrap_or(20).clamp(1, 100);
    (page, per_page)
}

pub fn offset(page: i64, per_page: i64) -> i64 {
    page.saturating_sub(1).saturating_mul(per_page)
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

pub fn ensure_max_len(value: Option<&str>, field: &str, max_chars: usize) -> ApiResult<()> {
    if let Some(value) = value
        && value.chars().count() > max_chars
    {
        return Err(AppError::validation(format!(
            "{field} must be at most {max_chars} characters"
        )));
    }
    Ok(())
}

pub fn ensure_no_nul(value: &str, field: &str) -> ApiResult<()> {
    if value.contains('\0') {
        return Err(AppError::validation(format!(
            "{field} must not contain NUL characters"
        )));
    }
    Ok(())
}

pub fn trim_required(value: &str, field: &str, max_chars: usize) -> ApiResult<String> {
    let value = value.trim();
    ensure_no_nul(value, field)?;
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
        .map(|value| value.replace('\0', ""))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub async fn fetch_event(pool: &PgPool, event_id: Uuid) -> ApiResult<Option<Event>> {
    let sql = format!("{EVENT_SELECT} WHERE e.id = $1");
    sqlx::query_as::<_, Event>(&sql)
        .bind(event_id)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

pub async fn fetch_event_tx(
    tx: &mut Transaction<'_, Postgres>,
    event_id: Uuid,
) -> ApiResult<Option<Event>> {
    let sql = format!("{EVENT_SELECT} WHERE e.id = $1");
    sqlx::query_as::<_, Event>(&sql)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(Into::into)
}

pub async fn load_event_for_update(
    tx: &mut Transaction<'_, Postgres>,
    event_id: Uuid,
) -> ApiResult<Event> {
    let sql = format!("{EVENT_SELECT} WHERE e.id = $1 FOR UPDATE OF e");
    sqlx::query_as::<_, Event>(&sql)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))
}

pub async fn fetch_organizer(pool: &PgPool, organizer_id: Uuid) -> ApiResult<Option<Organizer>> {
    sqlx::query_as::<_, Organizer>("SELECT * FROM organizers WHERE id = $1")
        .bind(organizer_id)
        .fetch_optional(pool)
        .await
        .map_err(Into::into)
}

pub async fn load_owned_event(pool: &PgPool, user: &User, event_id: Uuid) -> ApiResult<Event> {
    let event = fetch_event(pool, event_id)
        .await?
        .ok_or_else(|| AppError::not_found("Event not found"))?;
    ensure_event_manager(user, &event)?;
    Ok(event)
}

pub async fn load_owned_event_for_update(
    tx: &mut Transaction<'_, Postgres>,
    user: &User,
    event_id: Uuid,
) -> ApiResult<Event> {
    let event = load_event_for_update(tx, event_id).await?;
    ensure_event_manager(user, &event)?;
    Ok(event)
}

pub fn ensure_event_manager(user: &User, event: &Event) -> ApiResult<()> {
    if user.role == UserRole::Admin
        || (user.role == UserRole::Organizer && user.organizer_id == Some(event.organizer_id))
    {
        Ok(())
    } else {
        // Do not reveal whether another organizer owns the event.
        Err(AppError::not_found("Event not found"))
    }
}

pub fn ensure_scanner_access(user: &User, event: &Event) -> ApiResult<()> {
    if user.role == UserRole::Admin
        || (matches!(user.role, UserRole::Organizer | UserRole::Ticketing)
            && user.organizer_id == Some(event.organizer_id))
    {
        Ok(())
    } else {
        Err(AppError::forbidden(
            "You are not allowed to scan tickets for this event",
        ))
    }
}

pub async fn active_ticket_count(
    conn: &mut PgConnection,
    event_id: Uuid,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM tickets WHERE event_id = $1 AND status <> 'cancelled'")
        .bind(event_id)
        .fetch_one(conn)
        .await
}

/// Content type of an uploaded image, read from its magic bytes (never trust the client's header).
pub fn sniff_image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_image_types_from_magic_bytes() {
        assert_eq!(
            sniff_image_type(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some("image/jpeg")
        );
        assert_eq!(
            sniff_image_type(b"\x89PNG\r\n\x1a\n...."),
            Some("image/png")
        );
        assert_eq!(
            sniff_image_type(b"RIFF\0\0\0\0WEBPVP8 "),
            Some("image/webp")
        );
        assert_eq!(sniff_image_type(b"<svg onload=alert(1)>"), None);
        assert_eq!(sniff_image_type(b""), None);
    }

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
        assert_eq!(pagination(Some(i64::MAX), Some(100)), (MAX_PAGE, 100));
        assert_eq!(offset(3, 10), 20);
        assert_eq!(offset(MAX_PAGE, 100), (MAX_PAGE - 1) * 100);
    }
}
