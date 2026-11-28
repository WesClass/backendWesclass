use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Utc};
use quick_xml::de::from_str as from_xml_str;
use serde::Deserialize;
use serde_json::Value as JsonValue;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

const SOURCE: &str = "seoul_api";
const SYSTEM_ORGANIZER_NAME: &str = "Seoul Metropolitan Government";
const PAGE_SIZE: i64 = 1_000;
const MAX_PAGES: i64 = 50;
const KST_OFFSET_SECS: i32 = 9 * 3_600;
// "WESCLASS" as an advisory-lock id; stable across processes.
const SYNC_LOCK_ID: i64 = 0x5745_5343_4C41_5353;

#[derive(Debug, Default, Deserialize)]
struct XmlCultural {
    #[serde(rename = "list_total_count", default)]
    list_total_count: Option<i64>,
    #[serde(rename = "RESULT", default)]
    result: Option<XmlResult>,
    #[serde(rename = "row", default)]
    rows: Vec<XmlRow>,
}

#[derive(Debug, Default, Deserialize)]
struct XmlResult {
    #[serde(rename = "CODE", default)]
    code: Option<String>,
    #[serde(rename = "MESSAGE", default)]
    message: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct XmlRow {
    #[serde(rename = "CODENAME", default)]
    codename: Option<String>,
    #[serde(rename = "GUNAME", default)]
    guname: Option<String>,
    #[serde(rename = "TITLE", default)]
    title: Option<String>,
    #[serde(rename = "DATE", default)]
    date: Option<String>,
    #[serde(rename = "STRTDATE", default)]
    strtdate: Option<String>,
    #[serde(rename = "END_DATE", default)]
    end_date: Option<String>,
    #[serde(rename = "PLACE", default)]
    place: Option<String>,
    #[serde(rename = "ORG_NAME", default)]
    org_name: Option<String>,
    #[serde(rename = "USE_TRGT", default)]
    use_trgt: Option<String>,
    #[serde(rename = "MAIN_IMG", default)]
    main_img: Option<String>,
    #[serde(rename = "LOT", default)]
    lot: Option<String>,
    #[serde(rename = "LAT", default)]
    lat: Option<String>,
    #[serde(rename = "HMPG_ADDR", default)]
    hmpg_addr: Option<String>,
    #[serde(rename = "ORG_LINK", default)]
    org_link: Option<String>,
    #[serde(rename = "PROGRAM", default)]
    program: Option<String>,
    #[serde(rename = "ETC_DESC", default)]
    etc_desc: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct SeoulRow {
    codename: Option<String>,
    guname: Option<String>,
    title: Option<String>,
    date: Option<String>,
    strtdate: Option<String>,
    end_date: Option<String>,
    place: Option<String>,
    org_name: Option<String>,
    use_trgt: Option<String>,
    main_img: Option<String>,
    lot: Option<String>,
    lat: Option<String>,
    hmpg_addr: Option<String>,
    org_link: Option<String>,
    program: Option<String>,
    etc_desc: Option<String>,
}

impl From<XmlRow> for SeoulRow {
    fn from(row: XmlRow) -> Self {
        Self {
            codename: row.codename,
            guname: row.guname,
            title: row.title,
            date: row.date,
            strtdate: row.strtdate,
            end_date: row.end_date,
            place: row.place,
            org_name: row.org_name,
            use_trgt: row.use_trgt,
            main_img: row.main_img,
            lot: row.lot,
            lat: row.lat,
            hmpg_addr: row.hmpg_addr,
            org_link: row.org_link,
            program: row.program,
            etc_desc: row.etc_desc,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ImportedEvent {
    pub external_id: String,
    pub title: String,
    pub description: Option<String>,
    pub category: String,
    pub venue_name: String,
    pub district: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub is_outdoor: bool,
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub poster_url: Option<String>,
    pub homepage_url: Option<String>,
}

#[derive(Debug)]
pub enum SyncOutcome {
    AlreadyRunning,
    Completed {
        seen: i64,
        upserted: i64,
        skipped: i64,
    },
    Skipped(String),
}

pub struct SeoulClient {
    http: reqwest::Client,
    base: String,
    key: String,
}

impl SeoulClient {
    pub fn new(http: reqwest::Client, base: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            http,
            base: base.into(),
            key: key.into(),
        }
    }

    pub async fn sync(&self, pool: &PgPool) -> Result<SyncOutcome> {
        if self.key.trim().is_empty() {
            return Ok(SyncOutcome::Skipped("SEOUL_OPEN_API_KEY is not set".into()));
        }

        let mut lock_connection = pool.acquire().await?;
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(SYNC_LOCK_ID)
            .fetch_one(&mut *lock_connection)
            .await?;
        if !acquired {
            return Ok(SyncOutcome::AlreadyRunning);
        }

        let result = self.run_sync(pool).await;

        if let Err(error) = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(SYNC_LOCK_ID)
            .execute(&mut *lock_connection)
            .await
        {
            tracing::warn!(error = %error, "failed to release Seoul sync advisory lock");
        }

        result
    }

    async fn run_sync(&self, pool: &PgPool) -> Result<SyncOutcome> {
        let run_id: Uuid = sqlx::query_scalar(
            "INSERT INTO sync_runs (source, status) VALUES ($1, 'running') RETURNING id",
        )
        .bind(SOURCE)
        .fetch_one(pool)
        .await?;

        let outcome = self.run_sync_inner(pool).await;

        match &outcome {
            Ok((seen, upserted, skipped)) => {
                sqlx::query(
                    r#"
                    UPDATE sync_runs
                    SET status = 'success', finished_at = now(),
                        items_seen = $2, items_upserted = $3, items_skipped = $4
                    WHERE id = $1
                    "#,
                )
                .bind(run_id)
                .bind(*seen as i32)
                .bind(*upserted as i32)
                .bind(*skipped as i32)
                .execute(pool)
                .await?;
            }
            Err(error) => {
                sqlx::query(
                    r#"
                    UPDATE sync_runs
                    SET status = 'failed', finished_at = now(), error = $2
                    WHERE id = $1
                    "#,
                )
                .bind(run_id)
                .bind(error.to_string().chars().take(2_000).collect::<String>())
                .execute(pool)
                .await?;
            }
        }

        outcome.map(|(seen, upserted, skipped)| SyncOutcome::Completed {
            seen,
            upserted,
            skipped,
        })
    }

    async fn run_sync_inner(&self, pool: &PgPool) -> Result<(i64, i64, i64)> {
        let organizer_id = system_organizer_id(pool).await?;
        let mut seen = 0_i64;
        let mut upserted = 0_i64;
        let mut skipped = 0_i64;
        let mut total = i64::MAX;

        for page in 0..MAX_PAGES {
            let start = page * PAGE_SIZE + 1;
            let end = start + PAGE_SIZE - 1;
            let (rows, page_total) = self.fetch_page(start, end).await?;
            if page == 0 {
                total = if page_total > 0 { page_total } else { i64::MAX };
            }
            if rows.is_empty() {
                break;
            }
            seen += rows.len() as i64;

            let mut tx = pool.begin().await?;
            for row in &rows {
                match normalize_row(row, Utc::now()) {
                    Some(event) => {
                        upsert_event(&mut tx, organizer_id, &event).await?;
                        upserted += 1;
                    }
                    None => skipped += 1,
                }
            }
            tx.commit().await?;

            if (rows.len() as i64) < PAGE_SIZE || seen >= total {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        tracing::info!(seen, upserted, skipped, "Seoul event sync completed");
        Ok((seen, upserted, skipped))
    }

    async fn fetch_page(&self, start: i64, end: i64) -> Result<(Vec<SeoulRow>, i64)> {
        let json_body = self
            .fetch_raw("json", start, end)
            .await
            .context("Seoul API JSON request failed")?;
        match parse_json_response(&json_body) {
            Ok(parsed) => return Ok(parsed),
            Err(json_error) => {
                tracing::warn!(error = %json_error, "Seoul JSON response could not be parsed; trying XML");
            }
        }

        let xml_body = self
            .fetch_raw("xml", start, end)
            .await
            .context("Seoul API XML request failed")?;
        parse_xml_response(&xml_body)
            .with_context(|| format!("could not parse Seoul API response: {}", snippet(&xml_body)))
    }

    async fn fetch_raw(&self, response_type: &str, start: i64, end: i64) -> Result<String> {
        let url = format!(
            "{}/{}/{}/culturalEventInfo/{}/{}/",
            self.base.trim_end_matches('/'),
            self.key.trim(),
            response_type,
            start,
            end
        );
        let response = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| {
                // Do not leak the API key embedded in the URL into logs.
                anyhow::anyhow!("Seoul API request failed: {}", error.without_url())
            })?;
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("Seoul API returned {status}: {}", snippet(&body));
        }
        Ok(body)
    }
}

async fn system_organizer_id(pool: &PgPool) -> Result<Uuid> {
    sqlx::query_scalar(
        r#"
        INSERT INTO organizers (name, is_system, support_email)
        VALUES ($1, TRUE, 'opendata@seoul.go.kr')
        ON CONFLICT (name) DO UPDATE SET is_system = TRUE, updated_at = now()
        RETURNING id
        "#,
    )
    .bind(SYSTEM_ORGANIZER_NAME)
    .fetch_one(pool)
    .await
    .context("could not ensure the Seoul system organizer")
}

fn parse_json_response(body: &str) -> Result<(Vec<SeoulRow>, i64)> {
    let value: JsonValue = serde_json::from_str(body).context("response is not valid JSON")?;
    let info = value.get("culturalEventInfo").unwrap_or(&value);

    if let Some(result) = info.get("RESULT") {
        let code = json_string(result, "CODE").unwrap_or_default();
        if !code.is_empty() && code != "INFO-000" && code != "INFO-200" {
            let message = json_string(result, "MESSAGE").unwrap_or_default();
            bail!("Seoul API error {code}: {message}");
        }
    }

    let total = info
        .get("list_total_count")
        .and_then(|value| match value {
            JsonValue::Number(number) => number.as_i64(),
            JsonValue::String(string) => string.trim().parse().ok(),
            _ => None,
        })
        .unwrap_or(0);

    let rows = match info.get("row") {
        Some(JsonValue::Array(rows)) => rows.clone(),
        Some(JsonValue::Object(_)) => vec![info["row"].clone()],
        _ => Vec::new(),
    };
    let rows = rows
        .iter()
        .map(|row| SeoulRow {
            codename: json_string(row, "CODENAME"),
            guname: json_string(row, "GUNAME"),
            title: json_string(row, "TITLE"),
            date: json_string(row, "DATE"),
            strtdate: json_string(row, "STRTDATE"),
            end_date: json_string(row, "END_DATE"),
            place: json_string(row, "PLACE"),
            org_name: json_string(row, "ORG_NAME"),
            use_trgt: json_string(row, "USE_TRGT"),
            main_img: json_string(row, "MAIN_IMG"),
            lot: json_string(row, "LOT"),
            lat: json_string(row, "LAT"),
            hmpg_addr: json_string(row, "HMPG_ADDR"),
            org_link: json_string(row, "ORG_LINK"),
            program: json_string(row, "PROGRAM"),
            etc_desc: json_string(row, "ETC_DESC"),
        })
        .collect();

    Ok((rows, total))
}

fn parse_xml_response(body: &str) -> Result<(Vec<SeoulRow>, i64)> {
    let cultural: XmlCultural = from_xml_str(body).context("response is not valid XML")?;
    if let Some(result) = &cultural.result {
        let code = result.code.as_deref().unwrap_or_default().trim();
        if !code.is_empty() && code != "INFO-000" && code != "INFO-200" {
            bail!(
                "Seoul API error {code}: {}",
                result.message.as_deref().unwrap_or_default()
            );
        }
    }
    let total = cultural.list_total_count.unwrap_or(0);
    Ok((
        cultural.rows.into_iter().map(SeoulRow::from).collect(),
        total,
    ))
}

fn json_string(value: &JsonValue, key: &str) -> Option<String> {
    match value.get(key) {
        Some(JsonValue::String(string)) => {
            let trimmed = string.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(JsonValue::Number(number)) => Some(number.to_string()),
        Some(JsonValue::Bool(boolean)) => Some(boolean.to_string()),
        _ => None,
    }
}

fn normalize_row(row: &SeoulRow, now: DateTime<Utc>) -> Option<ImportedEvent> {
    let title = clean_optional(row.title.as_deref())?;
    let date_raw = row.date.as_deref().unwrap_or_default().trim();
    let (fallback_start, fallback_end) = parse_seoul_date_range(date_raw)?;

    let start_time = row
        .strtdate
        .as_deref()
        .and_then(|value| parse_kst_datetime(value, false))
        .unwrap_or(fallback_start);
    let end_time = row
        .end_date
        .as_deref()
        .and_then(parse_end_datetime)
        .or_else(|| fallback_end.map(end_of_day_if_midnight))
        .filter(|end| *end > start_time)
        .unwrap_or(start_time + chrono::Duration::hours(4));

    if end_time < now - chrono::Duration::days(30) {
        return None;
    }

    let place = clean_optional(row.place.as_deref());
    let org = clean_optional(row.org_name.as_deref());
    let homepage = clean_optional(row.hmpg_addr.as_deref())
        .or_else(|| clean_optional(row.org_link.as_deref()));
    let external_id = extract_cultcode(homepage.as_deref()).unwrap_or_else(|| {
        let mut hasher = Sha256::new();
        hasher.update(title.as_bytes());
        hasher.update(b"|");
        hasher.update(date_raw.as_bytes());
        hasher.update(b"|");
        hasher.update(place.as_deref().unwrap_or_default().as_bytes());
        hasher.update(b"|");
        hasher.update(org.as_deref().unwrap_or_default().as_bytes());
        hex::encode(hasher.finalize())
    });

    let mut description_parts = Vec::new();
    if let Some(program) = clean_optional(row.program.as_deref()) {
        description_parts.push(strip_html(&program));
    }
    if let Some(description) = clean_optional(row.etc_desc.as_deref()) {
        description_parts.push(strip_html(&description));
    }
    if let Some(target) = clean_optional(row.use_trgt.as_deref()) {
        description_parts.push(format!("Target audience: {}", strip_html(&target)));
    }
    let description = truncate_chars(
        &description_parts
            .into_iter()
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        5_000,
    );
    let description = if description.trim().is_empty() {
        None
    } else {
        Some(description)
    };

    let (latitude, longitude) = parse_coordinates(row.lat.as_deref(), row.lot.as_deref());
    let category = clean_optional(row.codename.as_deref()).unwrap_or_else(|| "Other".into());
    let district = clean_optional(row.guname.as_deref());
    let venue_name = place.clone().unwrap_or_else(|| "Seoul".to_string());
    let is_outdoor = looks_outdoor(&format!(
        "{} {} {} {}",
        venue_name,
        district.as_deref().unwrap_or_default(),
        category,
        row.org_name.as_deref().unwrap_or_default()
    ));

    Some(ImportedEvent {
        external_id,
        title,
        description,
        category,
        venue_name,
        district,
        latitude,
        longitude,
        is_outdoor,
        start_time,
        end_time,
        poster_url: clean_optional(row.main_img.as_deref()),
        homepage_url: homepage,
    })
}

async fn upsert_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    organizer_id: Uuid,
    event: &ImportedEvent,
) -> Result<()> {
    sqlx::query(
        r#"
        INSERT INTO events (
            organizer_id, source, external_id, title, description, category,
            start_time, end_time, venue_name, district, latitude, longitude,
            is_outdoor, access_type, price, capacity, remaining_capacity,
            poster_url, homepage_url, status
        )
        VALUES (
            $1, 'seoul_api', $2, $3, $4, $5,
            $6, $7, $8, $9, $10, $11,
            $12, 'free_open', 0, NULL, NULL,
            $13, $14, 'published'
        )
        ON CONFLICT (source, external_id) WHERE external_id IS NOT NULL
        DO UPDATE SET
            title = EXCLUDED.title,
            description = EXCLUDED.description,
            category = EXCLUDED.category,
            start_time = EXCLUDED.start_time,
            end_time = EXCLUDED.end_time,
            venue_name = EXCLUDED.venue_name,
            district = EXCLUDED.district,
            latitude = EXCLUDED.latitude,
            longitude = EXCLUDED.longitude,
            is_outdoor = EXCLUDED.is_outdoor,
            poster_url = EXCLUDED.poster_url,
            homepage_url = EXCLUDED.homepage_url,
            updated_at = now(),
            status = CASE
                WHEN events.status = 'cancelled' THEN events.status
                ELSE 'published'
            END
        "#,
    )
    .bind(organizer_id)
    .bind(&event.external_id)
    .bind(&event.title)
    .bind(&event.description)
    .bind(&event.category)
    .bind(event.start_time)
    .bind(event.end_time)
    .bind(&event.venue_name)
    .bind(&event.district)
    .bind(event.latitude)
    .bind(event.longitude)
    .bind(event.is_outdoor)
    .bind(&event.poster_url)
    .bind(&event.homepage_url)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub fn parse_seoul_date_range(value: &str) -> Option<(DateTime<Utc>, Option<DateTime<Utc>>)> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let (start_raw, end_raw) = match value.split_once('~') {
        Some((start, end)) => (start.trim(), end.trim()),
        None => (value, ""),
    };
    let start = parse_kst_datetime(start_raw, false)?;
    let end = if end_raw.is_empty() {
        None
    } else {
        parse_kst_datetime(end_raw, true)
    };
    Some((start, end))
}

fn parse_kst_datetime(value: &str, end_of_day: bool) -> Option<DateTime<Utc>> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let normalized = value.replace('T', " ");
    let kst = FixedOffset::east_opt(KST_OFFSET_SECS)?;

    for format in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, format) {
            return kst
                .from_local_datetime(&naive)
                .single()
                .map(|dt| dt.with_timezone(&Utc));
        }
    }
    for format in ["%Y-%m-%d", "%Y.%m.%d", "%Y/%m/%d"] {
        if let Ok(date) = NaiveDate::parse_from_str(&normalized, format) {
            let naive = if end_of_day {
                date.and_hms_opt(23, 59, 59)?
            } else {
                date.and_hms_opt(0, 0, 0)?
            };
            return kst
                .from_local_datetime(&naive)
                .single()
                .map(|dt| dt.with_timezone(&Utc));
        }
    }
    None
}

fn parse_end_datetime(value: &str) -> Option<DateTime<Utc>> {
    parse_kst_datetime(value, false).map(end_of_day_if_midnight)
}

fn end_of_day_if_midnight(value: DateTime<Utc>) -> DateTime<Utc> {
    let kst = FixedOffset::east_opt(KST_OFFSET_SECS).expect("KST offset is valid");
    let local = value.with_timezone(&kst);
    if local.time() == chrono::NaiveTime::from_hms_opt(0, 0, 0).expect("valid time") {
        value + chrono::Duration::days(1) - chrono::Duration::seconds(1)
    } else {
        value
    }
}

fn extract_cultcode(url: Option<&str>) -> Option<String> {
    let query = url?.split_once('?')?.1;
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "cultcode")
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn parse_coordinates(lat: Option<&str>, lon: Option<&str>) -> (Option<f64>, Option<f64>) {
    let lat = lat.and_then(|value| value.trim().parse::<f64>().ok());
    let lon = lon.and_then(|value| value.trim().parse::<f64>().ok());
    match (lat, lon) {
        (Some(lat), Some(lon))
            if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) =>
        {
            (Some(lat), Some(lon))
        }
        _ => (None, None),
    }
}

fn looks_outdoor(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "park", "plaza", "river", "hangang", "outdoor", "공원", "광장", "한강", "야외",
    ]
    .iter()
    .any(|keyword| text.contains(keyword))
}

fn clean_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn strip_html(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut in_tag = false;
    for character in input.chars() {
        match character {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => output.push(character),
            _ => {}
        }
    }
    let output = output
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut truncated = value.chars().take(max_chars).collect::<String>();
    truncated.push('…');
    truncated
}

fn snippet(body: &str) -> String {
    body.chars().take(500).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_date_ranges_in_kst() {
        let (start, end) = parse_seoul_date_range("2026-11-07~2026-11-09").unwrap();
        assert_eq!(start.to_string(), "2026-11-06 15:00:00 UTC");
        assert_eq!(end.unwrap().to_string(), "2026-11-09 14:59:59 UTC");
    }

    #[test]
    fn parses_datetime_ranges() {
        let (start, end) =
            parse_seoul_date_range("2026-11-07 19:30:00~2026-11-07 21:00:00").unwrap();
        assert_eq!(start.to_string(), "2026-11-07 10:30:00 UTC");
        assert_eq!(end.unwrap().to_string(), "2026-11-07 12:00:00 UTC");
    }

    #[test]
    fn parses_single_date() {
        let (start, end) = parse_seoul_date_range("2026.11.07").unwrap();
        assert_eq!(start.to_string(), "2026-11-06 15:00:00 UTC");
        assert!(end.is_none());
    }

    #[test]
    fn parses_json_payload() {
        let body = r#"{
            "culturalEventInfo": {
                "list_total_count": 1,
                "RESULT": {"CODE": "INFO-000", "MESSAGE": "OK"},
                "row": [{
                    "CODENAME": "콘서트",
                    "GUNAME": "중구",
                    "TITLE": "Seoul Jazz Night",
                    "DATE": "2026-11-07 19:00:00~2026-11-07 21:00:00",
                    "PLACE": "Seoul Plaza",
                    "ORG_NAME": "Seoul City",
                    "USE_FEE": "무료",
                    "MAIN_IMG": "https://example.com/a.jpg",
                    "LAT": "37.5663",
                    "LOT": "126.9779",
                    "IS_FREE": "무료"
                }]
            }
        }"#;
        let (rows, total) = parse_json_response(body).unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows.len(), 1);

        let event = normalize_row(&rows[0], Utc::now()).unwrap();
        assert_eq!(event.title, "Seoul Jazz Night");
        assert_eq!(event.latitude, Some(37.5663));
        assert_eq!(event.longitude, Some(126.9779));
        assert_eq!(event.district.as_deref(), Some("중구"));
        assert!(
            event.is_outdoor,
            "Seoul Plaza should be classified as outdoor"
        );
    }

    #[test]
    fn parses_xml_payload() {
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
        <culturalEventInfo>
            <list_total_count>1</list_total_count>
            <RESULT><CODE>INFO-000</CODE><MESSAGE>OK</MESSAGE></RESULT>
            <row>
                <CODENAME>전시</CODENAME>
                <GUNAME>종로구</GUNAME>
                <TITLE>Light Exhibition</TITLE>
                <DATE>2026-11-07~2026-11-09</DATE>
                <PLACE>Sejong Center</PLACE>
                <LAT>37.5725</LAT>
                <LOT>126.9760</LOT>
            </row>
        </culturalEventInfo>"#;
        let (rows, total) = parse_xml_response(body).unwrap();
        assert_eq!(total, 1);
        let event = normalize_row(&rows[0], Utc::now()).unwrap();
        assert_eq!(event.category, "전시");
        assert_eq!(
            event.end_time,
            event.start_time + chrono::Duration::days(3) - chrono::Duration::seconds(1)
        );
    }

    #[test]
    fn extracts_cultcode_from_homepage() {
        assert_eq!(
            extract_cultcode(Some(
                "https://culture.seoul.go.kr/culture/culture/cultureEvent/view.do?cultcode=160198&menuNo=200008"
            )),
            Some("160198".to_string())
        );
        assert_eq!(extract_cultcode(Some("https://example.com/no-query")), None);
    }

    #[test]
    fn end_date_midnight_becomes_end_of_day() {
        let end = parse_end_datetime("2027-02-28 00:00:00.0").unwrap();
        assert_eq!(end.to_string(), "2027-02-28 14:59:59 UTC");
    }

    #[test]
    fn strips_html_and_entities() {
        assert_eq!(
            strip_html("<b>Hello</b><br/>World&nbsp;now &amp; then"),
            "HelloWorld now & then"
        );
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate_chars("서울시", 2), "서울…");
    }

    #[test]
    fn normalizes_missing_coordinates_to_none() {
        assert_eq!(parse_coordinates(Some("37.5"), None), (None, None));
        assert_eq!(parse_coordinates(Some("abc"), Some("126.9")), (None, None));
    }

    #[test]
    fn rejects_api_errors() {
        let body = r#"{"RESULT":{"CODE":"ERROR-500","MESSAGE":"bad key"}}"#;
        assert!(parse_json_response(body).is_err());
    }
}
