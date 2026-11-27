use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use serde::Deserialize;

use crate::models::Event;
use crate::routes::helpers::EVENT_SELECT;
use crate::services::notifications;
use crate::state::AppState;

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
    temperature_c: Option<f64>,
    precipitation_probability: Option<i32>,
    precipitation_mm: Option<f64>,
    weather_code: Option<i32>,
    wind_speed_kmh: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct WeatherUpdate {
    pub rain_risk: bool,
    pub rain_probability: i16,
    pub precipitation_mm: f64,
    pub summary: String,
}

/// Refreshes outdoor events starting in the next 48 hours, as specified by SeoRouteDB.
pub async fn refresh_due(state: &AppState) -> Result<usize> {
    let sql = format!(
        r#"
        {EVENT_SELECT}
        WHERE e.is_outdoor = TRUE
          AND e.status = 'published'
          AND e.latitude IS NOT NULL
          AND e.longitude IS NOT NULL
          AND e.start_time BETWEEN now() AND now() + interval '48 hours'
          AND (e.weather_checked_at IS NULL OR e.weather_checked_at < now() - interval '3 hours')
        ORDER BY e.start_time ASC
        LIMIT 50
        "#
    );
    let events = sqlx::query_as::<_, Event>(&sql)
        .fetch_all(&state.db)
        .await?;

    let mut refreshed = 0;
    for event in events {
        match refresh_event(state, &event).await {
            Ok(update) => {
                refreshed += 1;
                if update.rain_risk {
                    let mut tx = state.db.begin().await?;
                    match notifications::create_weather_alerts(
                        &mut tx,
                        &event,
                        update.rain_probability,
                        update.precipitation_mm,
                        &update.summary,
                    )
                    .await
                    {
                        Ok(batch) => {
                            tx.commit().await?;
                            if !batch.user_ids.is_empty() {
                                tracing::info!(
                                    event_id = %event.id,
                                    recipients = batch.user_ids.len(),
                                    "queued high-risk weather alerts"
                                );
                            }
                            notifications::spawn_push(
                                state.clone(),
                                batch,
                                "weather_alert",
                                Some(event.id),
                            );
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

pub async fn refresh_event(state: &AppState, event: &Event) -> Result<WeatherUpdate> {
    let latitude = event
        .latitude
        .ok_or_else(|| anyhow::anyhow!("event has no latitude"))?;
    let longitude = event
        .longitude
        .ok_or_else(|| anyhow::anyhow!("event has no longitude"))?;

    let update = fetch_forecast(
        &state.http,
        &state.config.open_meteo_base,
        event,
        latitude,
        longitude,
    )
    .await?;

    sqlx::query(
        r#"
        UPDATE events
        SET rain_probability = $2,
            precipitation_mm = $3::numeric,
            rain_risk = $4,
            weather_checked_at = now(),
            updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(event.id)
    .bind(update.rain_probability)
    .bind(update.precipitation_mm)
    .bind(update.rain_risk)
    .execute(&state.db)
    .await?;

    Ok(update)
}

async fn fetch_forecast(
    http: &reqwest::Client,
    base_url: &str,
    event: &Event,
    latitude: f64,
    longitude: f64,
) -> Result<WeatherUpdate> {
    let now = Utc::now();
    if event.start_time > now + Duration::days(16) {
        bail!("event is outside the 16-day forecast horizon");
    }
    let window_start = (event.start_time - Duration::hours(1)).max(now - Duration::hours(2));
    let window_end = event.end_time.min(event.start_time + Duration::hours(6)) + Duration::hours(1);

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
                "temperature_2m,precipitation_probability,precipitation,weather_code,wind_speed_10m".to_string(),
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
    Ok(compute(&points))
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
            temperature_c: hourly.temperature_2m.get(index).copied().flatten(),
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

fn compute(points: &[HourPoint]) -> WeatherUpdate {
    let max_pop = points
        .iter()
        .filter_map(|point| point.precipitation_probability)
        .max()
        .unwrap_or(0)
        .clamp(0, 100) as i16;
    let precipitation_values = points
        .iter()
        .filter_map(|point| point.precipitation_mm)
        .collect::<Vec<_>>();
    let total_precip = precipitation_values.iter().sum::<f64>();
    let max_code = points
        .iter()
        .filter_map(|point| point.weather_code)
        .max()
        .unwrap_or(0);
    let max_wind = points
        .iter()
        .filter_map(|point| point.wind_speed_kmh)
        .fold(0.0_f64, f64::max);
    let temperature = points.iter().filter_map(|point| point.temperature_c).next();

    let rain_risk = max_pop >= 70 || total_precip > 5.0;
    let condition = match max_code {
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
    let summary = if rain_risk {
        format!(
            "{condition} likely; bring rain gear. Up to {max_pop}% chance and {total_precip:.1} mm expected."
        )
    } else if max_pop >= 40 || max_wind >= 30.0 {
        format!("{condition}; showers are possible (up to {max_pop}% chance).")
    } else {
        format!("{condition} expected (up to {max_pop}% chance).")
    };
    let summary = match temperature {
        Some(temperature) => format!("{summary} Around {temperature:.0}°C."),
        None => summary,
    };

    WeatherUpdate {
        rain_risk,
        rain_probability: max_pop,
        precipitation_mm: (total_precip * 10.0).round() / 10.0,
        summary,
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

    fn point(pop: i32, mm: f64, code: i32) -> HourPoint {
        HourPoint {
            temperature_c: Some(12.0),
            precipitation_probability: Some(pop),
            precipitation_mm: Some(mm),
            weather_code: Some(code),
            wind_speed_kmh: Some(8.0),
        }
    }

    #[test]
    fn flags_high_rain_risk() {
        let update = compute(&[point(80, 2.0, 61)]);
        assert!(update.rain_risk);
        assert_eq!(update.rain_probability, 80);
    }

    #[test]
    fn low_rain_is_not_risky() {
        let update = compute(&[point(20, 1.5, 1)]);
        assert!(!update.rain_risk);
        assert_eq!(update.precipitation_mm, 1.5);
    }

    #[test]
    fn parses_open_meteo_hours() {
        let parsed = parse_hour("2026-11-07T19:00").unwrap();
        assert_eq!(parsed.to_string(), "2026-11-07 19:00:00 UTC");
        assert!(parse_hour("nope").is_none());
    }
}
