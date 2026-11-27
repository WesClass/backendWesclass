use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

macro_rules! text_enum {
    ($name:ident, [$($variant:ident),+ $(,)?]) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
        #[sqlx(type_name = "text", rename_all = "snake_case")]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }
    };
}

text_enum!(UserRole, [Attendee, Organizer, Ticketing, Admin]);
text_enum!(EventSource, [Manual, SeoulApi]);
text_enum!(AccessType, [FreeOpen, FreeBooking, Paid]);
text_enum!(EventStatus, [Published, Postponed, Cancelled, Ended]);
text_enum!(TicketStatus, [Registered, Attended, Cancelled]);
text_enum!(PaymentStatus, [Pending, Success, Failed, Refunded]);
text_enum!(
    PaymentMethod,
    [SimulatedCard, SimulatedKakaopay, SimulatedNaverpay]
);
text_enum!(
    ScanResult,
    [Accepted, Duplicate, AlreadyUsed, Invalid, Expired]
);
text_enum!(
    NotificationType,
    [
        EventCancelled,
        EventUpdated,
        WeatherAlert,
        BookingConfirmed,
        General,
    ]
);

// ---------------------------------------------------------------------------
// Organizers and users
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Organizer {
    pub id: Uuid,
    pub name: String,
    pub certification_number: Option<String>,
    pub support_email: Option<String>,
    pub support_phone: Option<String>,
    pub is_system: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct User {
    pub id: Uuid,
    #[serde(skip_serializing)]
    pub firebase_uid: String,
    pub email: String,
    pub name: String,
    pub photo_url: Option<String>,
    pub role: UserRole,
    pub organizer_id: Option<Uuid>,
    pub is_active: bool,
    pub last_login_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Event {
    pub id: Uuid,
    pub organizer_id: Uuid,
    pub created_by: Option<Uuid>,
    pub source: EventSource,
    pub external_id: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub category: String,
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub venue_name: String,
    pub district: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub is_outdoor: bool,
    pub access_type: AccessType,
    pub price: i32,
    pub capacity: Option<i32>,
    pub remaining_capacity: Option<i32>,
    pub poster_url: Option<String>,
    pub homepage_url: Option<String>,
    pub status: EventStatus,
    pub rain_risk: bool,
    pub rain_probability: Option<i16>,
    pub precipitation_mm: Option<f64>,
    pub weather_checked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[sqlx(default)]
    pub organizer_name: String,
    #[sqlx(default)]
    pub interested_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventBrief {
    pub id: Uuid,
    pub title: String,
    pub category: String,
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub venue_name: String,
    pub district: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub is_outdoor: bool,
    pub access_type: AccessType,
    pub price: i32,
    pub remaining_capacity: Option<i32>,
    pub poster_url: Option<String>,
    pub status: EventStatus,
    pub rain_risk: bool,
    pub rain_probability: Option<i16>,
}

impl From<&Event> for EventBrief {
    fn from(event: &Event) -> Self {
        Self {
            id: event.id,
            title: event.title.clone(),
            category: event.category.clone(),
            start_time: event.start_time,
            end_time: event.end_time,
            venue_name: event.venue_name.clone(),
            district: event.district.clone(),
            latitude: event.latitude,
            longitude: event.longitude,
            is_outdoor: event.is_outdoor,
            access_type: event.access_type,
            price: event.price,
            remaining_capacity: event.remaining_capacity,
            poster_url: event.poster_url.clone(),
            status: event.status,
            rain_risk: event.rain_risk,
            rain_probability: event.rain_probability,
        }
    }
}

// ---------------------------------------------------------------------------
// Tickets and payments
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Ticket {
    pub id: Uuid,
    pub event_id: Uuid,
    pub user_id: Uuid,
    #[serde(skip_serializing)]
    pub ticket_secret: String,
    pub status: TicketStatus,
    pub booked_at: DateTime<Utc>,
    pub scanned_at: Option<DateTime<Utc>>,
    pub scanned_by: Option<Uuid>,
    pub cancelled_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Payment {
    pub id: Uuid,
    pub ticket_id: Uuid,
    pub user_id: Uuid,
    pub amount: i32,
    pub method: PaymentMethod,
    pub status: PaymentStatus,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TicketView {
    #[serde(flatten)]
    pub ticket: Ticket,
    pub event: EventBrief,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment: Option<Payment>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TicketManifestRow {
    pub id: Uuid,
    pub ticket_secret: String,
    pub status: TicketStatus,
    pub scanned_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TicketScan {
    pub id: Uuid,
    pub client_scan_id: Uuid,
    pub ticket_id: Option<Uuid>,
    pub event_id: Uuid,
    pub scanner_user_id: Uuid,
    pub device_id: String,
    pub result: ScanResult,
    pub scanned_at: DateTime<Utc>,
    pub synced_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Notifications and devices
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Notification {
    pub id: Uuid,
    pub user_id: Uuid,
    pub event_id: Option<Uuid>,
    pub r#type: NotificationType,
    pub title: String,
    pub body: String,
    pub is_read: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct DeviceTokenView {
    pub id: Uuid,
    pub platform: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Organizer views
// ---------------------------------------------------------------------------
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AttendeeRow {
    pub ticket_id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub email: String,
    pub status: TicketStatus,
    pub booked_at: DateTime<Utc>,
    pub scanned_at: Option<DateTime<Utc>>,
    pub amount: Option<i32>,
    pub payment_status: Option<PaymentStatus>,
}

#[derive(Debug, Clone, FromRow, Serialize)]
pub struct StaffRow {
    pub id: Uuid,
    pub email: String,
    pub name: String,
    pub role: UserRole,
    pub is_active: bool,
    pub last_login_at: Option<DateTime<Utc>>,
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
