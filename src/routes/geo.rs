//! Venue/address search for the organizer event form ("Select Address").
//!
//! The app calls this instead of Kakao directly, so the Kakao REST API key stays on the server
//! (`KAKAO_REST_API_KEY`) and is never shipped inside the APK.

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use serde::{Deserialize, Serialize};

use crate::auth::extractors::CurrentUser;
use crate::error::{ApiResult, AppError};
use crate::extract::ApiQuery;
use crate::routes::helpers::ensure_no_nul;
use crate::state::AppState;

const KAKAO_KEYWORD_URL: &str = "https://dapi.kakao.com/v2/local/search/keyword.json";
const MAX_QUERY_CHARS: usize = 100;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new().route("/geo/search", get(search_places))
}

#[derive(Debug, Deserialize)]
struct PlaceQuery {
    q: String,
}

#[derive(Debug, Serialize)]
struct Place {
    name: String,
    address: String,
    district: Option<String>,
    latitude: f64,
    longitude: f64,
}

#[derive(Debug, Deserialize)]
struct KakaoResponse {
    #[serde(default)]
    documents: Vec<KakaoDocument>,
}

#[derive(Debug, Deserialize)]
struct KakaoDocument {
    #[serde(default)]
    place_name: String,
    #[serde(default)]
    address_name: String,
    #[serde(default)]
    road_address_name: String,
    // Kakao sends coordinates as strings: x = longitude, y = latitude.
    #[serde(default)]
    x: String,
    #[serde(default)]
    y: String,
}

async fn search_places(
    State(state): State<AppState>,
    // Signed-in users only, so the server's Kakao quota is not open to the internet.
    CurrentUser(_user): CurrentUser,
    ApiQuery(query): ApiQuery<PlaceQuery>,
) -> ApiResult<Json<Vec<Place>>> {
    let q = query.q.trim();
    if q.is_empty() {
        return Err(AppError::validation("q is required"));
    }
    ensure_no_nul(q, "q")?;
    if q.chars().count() > MAX_QUERY_CHARS {
        return Err(AppError::validation(format!(
            "q must be at most {MAX_QUERY_CHARS} characters"
        )));
    }
    let Some(key) = state.config.kakao_rest_api_key.as_deref() else {
        return Err(AppError::service_unavailable(
            "Address search is not configured on the server",
        ));
    };

    let unavailable = || AppError::service_unavailable("Address search is temporarily unavailable");
    let response = state
        .http
        .get(KAKAO_KEYWORD_URL)
        .query(&[("query", q), ("size", "15")])
        .header("Authorization", format!("KakaoAK {key}"))
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "Kakao place search request failed");
            unavailable()
        })?;
    if !response.status().is_success() {
        tracing::error!(status = %response.status(), "Kakao place search returned an error");
        return Err(unavailable());
    }
    let body = response.json::<KakaoResponse>().await.map_err(|error| {
        tracing::error!(error = %error, "failed to parse Kakao place search response");
        unavailable()
    })?;

    Ok(Json(
        body.documents.into_iter().filter_map(to_place).collect(),
    ))
}

fn to_place(doc: KakaoDocument) -> Option<Place> {
    let longitude = doc.x.parse::<f64>().ok()?;
    let latitude = doc.y.parse::<f64>().ok()?;
    let address = if doc.road_address_name.trim().is_empty() {
        doc.address_name.clone()
    } else {
        doc.road_address_name
    };
    Some(Place {
        name: doc.place_name,
        address,
        district: district_of(&doc.address_name),
        latitude,
        longitude,
    })
}

/// "서울 마포구 서교동 367-11" → "마포구", the same form the Seoul Open API import stores.
fn district_of(address: &str) -> Option<String> {
    address
        .split(' ')
        .find(|part| part.chars().count() > 1 && part.ends_with('구'))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn district_is_the_gu_part_of_the_address() {
        assert_eq!(
            district_of("서울 마포구 서교동 367-11").as_deref(),
            Some("마포구")
        );
        assert_eq!(
            district_of("경기 성남시 분당구 정자동 1").as_deref(),
            Some("분당구")
        );
        assert_eq!(district_of("제주특별자치도 제주시 연동 1"), None);
    }

    #[test]
    fn place_prefers_road_address_and_skips_bad_coordinates() {
        let place = to_place(KakaoDocument {
            place_name: "롤링홀".into(),
            address_name: "서울 마포구 서교동 367-11".into(),
            road_address_name: "서울 마포구 어울마당로 35".into(),
            x: "126.9205".into(),
            y: "37.5509".into(),
        })
        .unwrap();
        assert_eq!(place.address, "서울 마포구 어울마당로 35");
        assert_eq!(place.district.as_deref(), Some("마포구"));
        assert_eq!(place.latitude, 37.5509);

        assert!(
            to_place(KakaoDocument {
                place_name: "x".into(),
                address_name: String::new(),
                road_address_name: String::new(),
                x: String::new(),
                y: "37.5".into(),
            })
            .is_none()
        );
    }
}
