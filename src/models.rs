use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;

macro_rules! string_enum {
    ($name:ident, $sql:literal, [$($variant:ident => $value:literal),+ $(,)?]) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
        #[sqlx(type_name = $sql, rename_all = "snake_case")]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }
    };
}

string_enum!(UserRole, "user_role", [
    User => "user",
    Organizer => "organizer",
    Handler => "handler",
    Admin => "admin",
]);

string_enum!(EventStatus, "event_status", [
    Draft => "draft",
    Published => "published",
    Cancelled => "cancelled",
    Completed => "completed",
]);

string_enum!(BookingStatus, "booking_status", [
    Confirmed => "confirmed",
    Cancelled => "cancelled",
    CheckedIn => "checked_in",
]);

string_enum!(TicketStatus, "ticket_status", [
    Active => "active",
    CheckedIn => "checked_in",
    Cancelled => "cancelled",
    Revoked => "revoked",
]);

string_enum!(ScanResult, "scan_result", [
    Accepted => "accepted",
    Duplicate => "duplicate",
    Rejected => "rejected",
    Invalid => "invalid",
]);

string_enum!(NotificationKind, "notification_kind", [
    BookingConfirmed => "booking_confirmed",
    BookingCancelled => "booking_cancelled",
    EventCancelled => "event_cancelled",
    EventUpdated => "event_updated",
    WeatherAlert => "weather_alert",
    System => "system",
]);

string_enum!(PushStatus, "push_status", [
    Pending => "pending",
    Sent => "sent",
    Failed => "failed",
    Skipped => "skipped",
]);

string_enum!(RiskLevel, "risk_level", [
    Low => "low",
    Moderate => "moderate",
    High => "high",
    Unknown => "unknown",
]);

// ---------------------------------------------------------------------------
// Users
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct User {
    pub id: Uuid,
    #[serde(skip_serializing)]
    pub firebase_uid: Option<String>,
    pub email: String,
    pub display_name: String,
    pub photo_url: Option<String>,
    pub role: UserRole,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct OrganizerProfile {
    pub user_id: Uuid,
    pub organization_name: String,
    pub contact_email: Option<String>,
    pub description: Option<String>,
    pub verified: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct OrganizerSummary {
    pub id: Uuid,
    pub display_name: String,
    pub organization_name: Option<String>,
    pub verified: Option<bool>,
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Event {
    pub id: Uuid,
    #[serde(skip_serializing)]
    pub external_source: String,
    #[serde(skip_serializing)]
    pub external_id: Option<String>,
    pub organizer_id: Option<Uuid>,
    pub title: String,
    pub description: String,
    pub category: String,
    pub venue_name: String,
    pub address: String,
    pub district: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: Option<DateTime<Utc>>,
    pub is_free: bool,
    pub price_krw: i32,
    pub capacity: Option<i32>,
    pub image_url: Option<String>,
    pub source_url: Option<String>,
    pub status: EventStatus,
    pub cancellation_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Populated by discovery queries.
    #[sqlx(default)]
    pub booked_count: i64,
    /// Populated by discovery queries from the latest weather snapshot.
    #[sqlx(default)]
    pub weather_risk: Option<RiskLevel>,
}

impl Event {
    pub fn remaining_capacity(&self) -> Option<i32> {
        self.capacity
            .map(|capacity| (capacity - self.booked_count as i32).max(0))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EventBrief {
    pub id: Uuid,
    pub title: String,
    pub category: String,
    pub venue_name: String,
    pub address: String,
    pub district: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: Option<DateTime<Utc>>,
    pub image_url: Option<String>,
    pub status: EventStatus,
    pub is_free: bool,
    pub price_krw: i32,
}

impl From<&Event> for EventBrief {
    fn from(event: &Event) -> Self {
        Self {
            id: event.id,
            title: event.title.clone(),
            category: event.category.clone(),
            venue_name: event.venue_name.clone(),
            address: event.address.clone(),
            district: event.district.clone(),
            latitude: event.latitude,
            longitude: event.longitude,
            starts_at: event.starts_at,
            ends_at: event.ends_at,
            image_url: event.image_url.clone(),
            status: event.status,
            is_free: event.is_free,
            price_krw: event.price_krw,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct EventResponse {
    #[serde(flatten)]
    pub event: Event,
    pub remaining_capacity: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<OrganizerSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weather: Option<WeatherSnapshot>,
}

impl EventResponse {
    pub fn from_event(
        event: Event,
        organizer: Option<OrganizerSummary>,
        weather: Option<WeatherSnapshot>,
    ) -> Self {
        let remaining_capacity = event.remaining_capacity();
        Self {
            event,
            remaining_capacity,
            organizer,
            weather,
        }
    }
}

// ---------------------------------------------------------------------------
// Bookings and tickets
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Booking {
    pub id: Uuid,
    pub event_id: Uuid,
    pub user_id: Uuid,
    pub status: BookingStatus,
    pub payment_status: String,
    pub payment_ref: Option<String>,
    pub booked_at: DateTime<Utc>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Ticket {
    pub id: Uuid,
    pub booking_id: Uuid,
    pub event_id: Uuid,
    pub user_id: Uuid,
    pub status: TicketStatus,
    pub checked_in_at: Option<DateTime<Utc>>,
    pub checked_in_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BookingView {
    #[serde(flatten)]
    pub booking: Booking,
    pub event: EventBrief,
    pub ticket: Ticket,
}

#[derive(Debug, Clone, Serialize)]
pub struct TicketView {
    #[serde(flatten)]
    pub ticket: Ticket,
    pub event: EventBrief,
}

// ---------------------------------------------------------------------------
// Weather
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct WeatherSnapshot {
    pub id: Uuid,
    pub event_id: Uuid,
    pub fetched_at: DateTime<Utc>,
    pub forecast_for: DateTime<Utc>,
    pub temperature_c: Option<f64>,
    pub apparent_temperature_c: Option<f64>,
    pub precipitation_probability: Option<i32>,
    pub precipitation_mm: Option<f64>,
    pub weather_code: Option<i32>,
    pub wind_speed_kmh: Option<f64>,
    pub risk: RiskLevel,
    pub summary: String,
    pub hourly: Value,
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Notification {
    pub id: Uuid,
    pub user_id: Uuid,
    pub event_id: Option<Uuid>,
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
    pub data: Value,
    pub read_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing)]
    pub push_status: PushStatus,
    #[serde(skip_serializing)]
    pub push_attempts: i32,
    #[serde(skip_serializing)]
    pub push_error: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow)]
pub struct PushToken {
    pub id: Uuid,
    pub user_id: Uuid,
    pub token: String,
    pub platform: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct PushTokenView {
    pub id: Uuid,
    pub platform: String,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Gate and scans
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct GateAssignment {
    pub id: Uuid,
    pub event_id: Uuid,
    pub handler_id: Uuid,
    pub gate_id: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ScanView {
    pub id: Uuid,
    pub client_scan_id: String,
    pub ticket_id: Option<Uuid>,
    pub event_id: Uuid,
    pub gate_id: String,
    pub device_id: Option<String>,
    pub scanned_at: DateTime<Utc>,
    pub synced_at: DateTime<Utc>,
    pub result: ScanResult,
    pub reason: Option<String>,
    pub offline: bool,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AttendeeRow {
    pub booking_id: Uuid,
    pub booking_status: BookingStatus,
    pub payment_status: String,
    pub booked_at: DateTime<Utc>,
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub ticket_id: Option<Uuid>,
    pub ticket_status: Option<TicketStatus>,
    pub checked_in_at: Option<DateTime<Utc>>,
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SyncRun {
    pub id: Uuid,
    pub source: String,
    pub status: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub items_seen: i32,
    pub items_upserted: i32,
    pub items_skipped: i32,
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// Pagination
// ---------------------------------------------------------------------------
#[derive(Debug, Serialize)]
pub struct PageMeta {
    pub page: i64,
    pub per_page: i64,
    pub total: i64,
    pub total_pages: i64,
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub data: Vec<T>,
    pub meta: PageMeta,
}

impl<T> Page<T> {
    pub fn new(data: Vec<T>, page: i64, per_page: i64, total: i64) -> Self {
        let total_pages = if total == 0 {
            0
        } else {
            (total + per_page - 1) / per_page
        };
        Self {
            data,
            meta: PageMeta {
                page,
                per_page,
                total,
                total_pages,
            },
        }
    }
}
