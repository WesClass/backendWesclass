use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::models::{Event, RiskLevel, WeatherSnapshot};
use crate::services::notifications;

#[derive(Debug, Deserialize)]
struct OpenMeteoResponse {
    #[serde(default)]
    hourly: Option<Hourly>,
}

#[derive(Debug, Default, Deserialize)]
struct Hourly {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default)]
    temperature_2m: Vec<Option<f64>>,
    #[serde(default)]
    apparent_temperature: Vec<Option<f64>>,
    #[serde(default)]
    precipitation_probability: Vec<Option<i32>>,
    #[serde(default)]
    precipitation: Vec<Option<f64>>,
    #[serde(default)]
    weather_code: Vec<Option<i32>>,
    #[serde(default)]
    wind_speed_10m: Vec<Option<f64>>,
}

#[derive(Debug, Clone)]
struct HourPoint {
    time: DateTime<Utc>,
    temperature_c: Option<f64>,
    apparent_temperature_c: Option<f64>,
    precipitation_probability: Option<i32>,
    precipitation_mm: Option<f64>,
    weather_code: Option<i32>,
    wind_speed_kmh: Option<f64>,
}

/// Refreshes forecasts for published events in the next 72 hours.
pub async fn refresh_due(pool: &PgPool, http: &reqwest::Client, base_url: &str) -> Result<usize> {
    let events = sqlx::query_as::<_, Event>(
        r#"
        SELECT e.*
        FROM events e
        LEFT JOIN weather_snapshots w ON w.event_id = e.id
        WHERE e.status = 'published'
          AND e.latitude IS NOT NULL
          AND e.longitude IS NOT NULL
          AND e.starts_at BETWEEN now() - interval '2 hours' AND now() + interval '72 hours'
          AND (w.id IS NULL OR w.fetched_at < now() - interval '3 hours')
        ORDER BY e.starts_at ASC
        LIMIT 50
        "#,
    )
    .fetch_all(pool)
    .await?;

    let mut refreshed = 0;
    for event in events {
        match refresh_event(pool, http, base_url, &event).await {
            Ok(snapshot) => {
                refreshed += 1;
                if snapshot.risk == RiskLevel::High {
                    let mut tx = pool.begin().await?;
                    match notifications::enqueue_weather_alert(
                        &mut tx,
                        &event,
                        snapshot.risk,
                        &snapshot.summary,
                    )
                    .await
                    {
                        Ok(created) => {
                            tx.commit().await?;
                            if created > 0 {
                                tracing::info!(
                                    event_id = %event.id,
                                    created,
                                    "queued high-risk weather alerts"
                                );
                            }
                        }
                        Err(error) => {
                            tx.rollback().await.ok();
                            tracing::error!(
                                event_id = %event.id,
                                error = %error,
                                "failed to queue weather alerts"
                            );
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(event_id = %event.id, error = %error, "weather refresh failed");
            }
        }
    }
    Ok(refreshed)
}

pub async fn refresh_event(
    pool: &PgPool,
    http: &reqwest::Client,
    base_url: &str,
    event: &Event,
) -> Result<WeatherSnapshot> {
    let latitude = event
        .latitude
        .ok_or_else(|| anyhow::anyhow!("event has no latitude"))?;
    let longitude = event
        .longitude
        .ok_or_else(|| anyhow::anyhow!("event has no longitude"))?;

    let snapshot = fetch_forecast(http, base_url, event, latitude, longitude).await?;

    let stored = sqlx::query_as::<_, WeatherSnapshot>(
        r#"
        INSERT INTO weather_snapshots (
            event_id, forecast_for, temperature_c, apparent_temperature_c,
            precipitation_probability, precipitation_mm, weather_code,
            wind_speed_kmh, risk, summary, hourly
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        ON CONFLICT (event_id) DO UPDATE SET
            fetched_at = now(),
            forecast_for = EXCLUDED.forecast_for,
            temperature_c = EXCLUDED.temperature_c,
            apparent_temperature_c = EXCLUDED.apparent_temperature_c,
            precipitation_probability = EXCLUDED.precipitation_probability,
            precipitation_mm = EXCLUDED.precipitation_mm,
            weather_code = EXCLUDED.weather_code,
            wind_speed_kmh = EXCLUDED.wind_speed_kmh,
            risk = EXCLUDED.risk,
            summary = EXCLUDED.summary,
            hourly = EXCLUDED.hourly
        RETURNING *
        "#,
    )
    .bind(event.id)
    .bind(event.starts_at)
    .bind(snapshot.temperature_c)
    .bind(snapshot.apparent_temperature_c)
    .bind(snapshot.precipitation_probability)
    .bind(snapshot.precipitation_mm)
    .bind(snapshot.weather_code)
    .bind(snapshot.wind_speed_kmh)
    .bind(snapshot.risk)
    .bind(&snapshot.summary)
    .bind(&snapshot.hourly)
    .fetch_one(pool)
    .await?;

    Ok(stored)
}

struct ComputedForecast {
    temperature_c: Option<f64>,
    apparent_temperature_c: Option<f64>,
    precipitation_probability: Option<i32>,
    precipitation_mm: Option<f64>,
    weather_code: Option<i32>,
    wind_speed_kmh: Option<f64>,
    risk: RiskLevel,
    summary: String,
    hourly: Value,
}

async fn fetch_forecast(
    http: &reqwest::Client,
    base_url: &str,
    event: &Event,
    latitude: f64,
    longitude: f64,
) -> Result<ComputedForecast> {
    let now = Utc::now();
    if event.starts_at > now + Duration::days(16) {
        bail!("event is outside the 16-day forecast horizon");
    }
    let window_start = (event.starts_at - Duration::hours(1)).max(now - Duration::hours(2));
    let window_end = event
        .ends_at
        .unwrap_or(event.starts_at + Duration::hours(3))
        .min(event.starts_at + Duration::hours(6))
        + Duration::hours(1);

    let start_date = window_start.format("%Y-%m-%d").to_string();
    let end_date = window_end.format("%Y-%m-%d").to_string();
    let url = format!("{}/v1/forecast", base_url.trim_end_matches('/'));

    let response = http
        .get(url)
        .query(&[
            ("latitude", latitude.to_string()),
            ("longitude", longitude.to_string()),
            (
                "hourly",
                "temperature_2m,apparent_temperature,precipitation_probability,precipitation,weather_code,wind_speed_10m".to_string(),
            ),
            ("start_date", start_date),
            ("end_date", end_date),
            ("timezone", "UTC".to_string()),
            ("wind_speed_unit", "kmh".to_string()),
        ])
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .context("Open-Meteo request failed")?;

    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("Open-Meteo returned {status}: {}", snippet(&body));
    }

    let parsed: OpenMeteoResponse =
        serde_json::from_str(&body).context("Open-Meteo returned invalid JSON")?;
    let hourly = parsed
        .hourly
        .ok_or_else(|| anyhow::anyhow!("Open-Meteo response has no hourly data"))?;
    let points = collect_points(hourly, window_start, window_end)?;
    Ok(compute(event.starts_at, &points))
}

fn collect_points(
    hourly: Hourly,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) -> Result<Vec<HourPoint>> {
    let mut points = Vec::new();
    for (index, time) in hourly.time.iter().enumerate() {
        let Some(time) = parse_hour(time) else {
            continue;
        };
        if time < window_start || time > window_end {
            continue;
        }
        points.push(HourPoint {
            time,
            temperature_c: hourly.temperature_2m.get(index).copied().flatten(),
            apparent_temperature_c: hourly.apparent_temperature.get(index).copied().flatten(),
            precipitation_probability: hourly
                .precipitation_probability
                .get(index)
                .copied()
                .flatten(),
            precipitation_mm: hourly.precipitation.get(index).copied().flatten(),
            weather_code: hourly.weather_code.get(index).copied().flatten(),
            wind_speed_kmh: hourly.wind_speed_10m.get(index).copied().flatten(),
        });
    }
    if points.is_empty() {
        bail!("Open-Meteo response did not cover the event window");
    }
    Ok(points)
}

fn compute(event_start: DateTime<Utc>, points: &[HourPoint]) -> ComputedForecast {
    let max_pop = points
        .iter()
        .filter_map(|point| point.precipitation_probability)
        .max();
    let precipitation_values = points
        .iter()
        .filter_map(|point| point.precipitation_mm)
        .collect::<Vec<_>>();
    let total_precip =
        (!precipitation_values.is_empty()).then(|| precipitation_values.iter().sum::<f64>());
    let max_wind = points
        .iter()
        .filter_map(|point| point.wind_speed_kmh)
        .fold(None, |max: Option<f64>, value| {
            Some(max.map_or(value, |max| max.max(value)))
        });
    let max_code = points.iter().filter_map(|point| point.weather_code).max();

    let nearest = points
        .iter()
        .min_by_key(|point| (point.time - event_start).num_seconds().unsigned_abs())
        .unwrap_or(&points[0]);

    let risk = classify_risk(max_pop, total_precip, max_code, max_wind);
    let summary = summarize(
        risk,
        max_pop,
        total_precip.unwrap_or(0.0),
        max_code,
        nearest.temperature_c,
    );
    let hourly_json = Value::Array(
        points
            .iter()
            .map(|point| {
                json!({
                    "time": point.time,
                    "temperature_c": point.temperature_c,
                    "precipitation_probability": point.precipitation_probability,
                    "precipitation_mm": point.precipitation_mm,
                    "weather_code": point.weather_code,
                    "wind_speed_kmh": point.wind_speed_kmh,
                })
            })
            .collect(),
    );

    ComputedForecast {
        temperature_c: nearest.temperature_c,
        apparent_temperature_c: nearest.apparent_temperature_c,
        precipitation_probability: max_pop,
        precipitation_mm: total_precip.map(|total| (total * 10.0).round() / 10.0),
        weather_code: max_code,
        wind_speed_kmh: max_wind,
        risk,
        summary,
        hourly: hourly_json,
    }
}

pub fn classify_risk(
    precipitation_probability: Option<i32>,
    precipitation_mm: Option<f64>,
    weather_code: Option<i32>,
    wind_speed_kmh: Option<f64>,
) -> RiskLevel {
    if precipitation_probability.is_none()
        && precipitation_mm.is_none()
        && weather_code.is_none()
        && wind_speed_kmh.is_none()
    {
        return RiskLevel::Unknown;
    }

    let pop = precipitation_probability.unwrap_or(0);
    let precip = precipitation_mm.unwrap_or(0.0);
    let code = weather_code.unwrap_or(0);
    let wind = wind_speed_kmh.unwrap_or(0.0);

    if pop >= 70 || precip >= 5.0 || code >= 95 || wind >= 50.0 {
        return RiskLevel::High;
    }
    if pop >= 40
        || precip >= 1.0
        || matches!(code, 45 | 48 | 51..=67 | 71..=77 | 80..=86)
        || wind >= 30.0
    {
        return RiskLevel::Moderate;
    }
    RiskLevel::Low
}

fn summarize(
    risk: RiskLevel,
    precipitation_probability: Option<i32>,
    precipitation_mm: f64,
    weather_code: Option<i32>,
    temperature_c: Option<f64>,
) -> String {
    let condition = match weather_code.unwrap_or(0) {
        0 | 1 => "Clear skies",
        2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51..=57 => "Drizzle",
        61..=67 => "Rain",
        71..=77 => "Snow",
        80..=82 => "Rain showers",
        85 | 86 => "Snow showers",
        95..=99 => "Thunderstorms",
        _ => "Mixed conditions",
    };
    let chance = precipitation_probability.unwrap_or(0);
    let temperature = temperature_c
        .map(|temperature| format!(" Around {temperature:.0}°C."))
        .unwrap_or_default();

    match risk {
        RiskLevel::High => format!(
            "{condition} likely around the event ({chance}% precipitation chance, {precipitation_mm:.1} mm expected).{temperature} Consider indoor backup plans."
        ),
        RiskLevel::Moderate => format!(
            "{condition} possible around the event ({chance}% precipitation chance, {precipitation_mm:.1} mm expected).{temperature} Bring suitable clothing."
        ),
        RiskLevel::Low => format!(
            "{condition} expected around the event ({chance}% precipitation chance).{temperature}"
        ),
        RiskLevel::Unknown => "Weather data is currently unavailable.".to_string(),
    }
}

fn parse_hour(value: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(value.trim(), "%Y-%m-%dT%H:%M")
        .ok()
        .map(|naive| naive.and_utc())
}

fn snippet(body: &str) -> String {
    body.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_high_risk() {
        assert_eq!(
            classify_risk(Some(80), Some(0.5), Some(61), Some(10.0)),
            RiskLevel::High
        );
        assert_eq!(
            classify_risk(Some(10), Some(6.0), Some(61), Some(5.0)),
            RiskLevel::High
        );
        assert_eq!(
            classify_risk(Some(10), Some(0.0), Some(95), Some(5.0)),
            RiskLevel::High
        );
    }

    #[test]
    fn classifies_moderate_and_low() {
        assert_eq!(
            classify_risk(Some(50), Some(0.0), Some(3), Some(5.0)),
            RiskLevel::Moderate
        );
        assert_eq!(
            classify_risk(Some(0), Some(0.0), Some(1), Some(5.0)),
            RiskLevel::Low
        );
    }

    #[test]
    fn missing_data_is_unknown() {
        assert_eq!(classify_risk(None, None, None, None), RiskLevel::Unknown);
    }

    #[test]
    fn parses_open_meteo_hours() {
        let parsed = parse_hour("2026-11-07T19:00").unwrap();
        assert_eq!(parsed.to_string(), "2026-11-07 19:00:00 UTC");
        assert!(parse_hour("nope").is_none());
    }

    #[test]
    fn computes_event_window() {
        let start = "2026-11-07T19:00:00"
            .parse::<NaiveDateTime>()
            .unwrap()
            .and_utc();
        let points = vec![
            HourPoint {
                time: start - Duration::hours(1),
                temperature_c: Some(12.0),
                apparent_temperature_c: Some(11.0),
                precipitation_probability: Some(10),
                precipitation_mm: Some(0.0),
                weather_code: Some(1),
                wind_speed_kmh: Some(4.0),
            },
            HourPoint {
                time: start,
                temperature_c: Some(13.0),
                apparent_temperature_c: Some(12.0),
                precipitation_probability: Some(75),
                precipitation_mm: Some(3.0),
                weather_code: Some(61),
                wind_speed_kmh: Some(12.0),
            },
        ];
        let computed = compute(start, &points);
        assert_eq!(computed.risk, RiskLevel::High);
        assert_eq!(computed.temperature_c, Some(13.0));
        assert_eq!(computed.precipitation_probability, Some(75));
        assert!(computed.summary.contains("Rain"));
        assert!(computed.hourly.as_array().is_some());
    }
}
