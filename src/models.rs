use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sqlx::FromRow;
use time::{Date, OffsetDateTime, Time};
use utoipa::ToSchema;

fn serialize_optional_patch_field<S, T>(
    value: &Option<Option<T>>,
    serializer: S,
) -> Result<S::Ok, S::Error>
where
    S: Serializer,
    T: Serialize,
{
    match value {
        Some(Some(inner)) => serializer.serialize_some(inner),
        Some(None) | None => serializer.serialize_none(),
    }
}

fn deserialize_optional_patch_field<'de, D, T>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

// Preserve the difference between an omitted field and an explicit null.
macro_rules! date_time_patch {
    ($module:ident, $type:ty, $format:literal) => {
        mod $module {
            use super::*;

            #[derive(Deserialize, Serialize)]
            struct Formatted(#[serde(with = $format)] $type);

            pub(super) fn serialize<S: Serializer>(
                value: &Option<Option<$type>>,
                serializer: S,
            ) -> Result<S::Ok, S::Error> {
                serialize_optional_patch_field(&value.map(|inner| inner.map(Formatted)), serializer)
            }

            pub(super) fn deserialize<'de, D: Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Option<Option<$type>>, D::Error> {
                deserialize_optional_patch_field::<_, Formatted>(deserializer)
                    .map(|value| value.map(|inner| inner.map(|formatted| formatted.0)))
            }
        }
    };
}

date_time_patch!(date_patch, Date, "crate::datetime::calendar_date");
date_time_patch!(time_patch, Time, "crate::datetime::wall_time");

#[derive(Serialize, Deserialize, ToSchema)]
pub struct LoginPayload {
    /// Email or identifier (handle)
    #[serde(alias = "email", alias = "handle")]
    pub identifier: String,
    pub password: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct RegisterPayload {
    pub email: String,
    pub password: Option<String>,
    pub handle: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct VerifyEmailPayload {
    pub token: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct CompleteRegistrationPayload {
    pub token: String,
    pub password: String,
    pub handle: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct Claims {
    #[serde(default)]
    pub session_version: i64,
    pub sub: String,
    pub exp: usize,
    pub handle: String,
}

#[derive(Serialize, ToSchema)]
pub struct TokenResponse {
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    pub public_id: String,
    pub email: String,
    pub handle: String,
}

#[derive(Serialize, ToSchema)]
pub struct StatusResponse {
    pub status: String,
}

#[derive(Deserialize, ToSchema)]
pub struct OAuthPayload {
    #[serde(default)]
    pub android: bool,
    #[serde(rename = "authorizationCode", alias = "authorization_code")]
    pub authorization_code: Option<String>,
    #[serde(rename = "idToken", alias = "id_token")]
    pub id_token: Option<String>,
    #[serde(rename = "accessToken", alias = "access_token")]
    pub access_token: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct AppleClaims {
    pub sub: String,
    pub email: Option<String>,
    pub email_verified: Option<serde_json::Value>,
    pub exp: usize,
    pub iss: String,
    pub aud: String,
}

#[derive(Serialize, ToSchema)]
pub struct ErrorResponse {
    pub error: String,
    pub details: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct MeResponse {
    pub public_id: String,
    pub email: String,
    pub exp: usize,
    pub handle: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RealtimeTicketResponse {
    pub ticket: String,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub expires_at: OffsetDateTime,
    pub event_id: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct HealthResponse {
    pub status: String,
    pub db: Option<String>,
    pub redis: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct Item {
    pub item_id: i64,
    pub type_id: i64,
    pub name_item: String,
    pub max_quantity: i32,
    pub unit_label: String,
    pub item_kind: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ItemPayload {
    pub type_id: i64,
    pub name_item: String,
    pub max_quantity: i32,
    pub unit_label: String,
    pub item_kind: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ItemPatchPayload {
    pub type_id: Option<i64>,
    pub name_item: Option<String>,
    pub max_quantity: Option<i32>,
    pub unit_label: Option<String>,
    pub item_kind: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct Event {
    pub event_id: i64,
    pub name_event: String,
    pub description: String,
    #[serde(with = "crate::datetime::calendar_date")]
    pub date_event: Date,
    #[serde(with = "crate::datetime::wall_time")]
    #[schema(value_type = String)]
    pub start_time: Time,
    #[serde(default, with = "crate::datetime::calendar_date::option")]
    pub end_date: Option<Date>,
    #[serde(default, with = "crate::datetime::wall_time::option")]
    #[schema(value_type = Option<String>)]
    pub end_time: Option<Time>,
    pub timezone: String,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub start_at: OffsetDateTime,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub effective_end_at: OffsetDateTime,
    pub lifecycle_status: String,
    #[serde(default, with = "crate::datetime::utc_timestamp::option")]
    pub deleted_at: Option<OffsetDateTime>,
    #[serde(default, with = "crate::datetime::utc_timestamp::option")]
    pub purge_at: Option<OffsetDateTime>,
    pub deletion_reason: Option<String>,
    #[serde(default, with = "crate::datetime::calendar_date::option")]
    pub invitation_deadline: Option<Date>,
    pub address: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub payment_provider_id: Option<i32>,
    pub payment_identifier: Option<String>,
    pub payment_requested_amount: Option<f64>,
    #[serde(default)]
    pub payment_per_person: bool,
    pub playlist_url: Option<String>,
    pub playlist_provider: Option<String>,
    #[serde(default)]
    pub enabled_features: Vec<String>,
    pub owner_email: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventPayload {
    pub name_event: String,
    pub description: String,
    #[serde(with = "crate::datetime::calendar_date")]
    pub date_event: Date,
    #[serde(with = "crate::datetime::wall_time")]
    #[schema(value_type = String)]
    pub start_time: Time,
    #[serde(default, with = "crate::datetime::calendar_date::option")]
    pub end_date: Option<Date>,
    #[serde(default, with = "crate::datetime::wall_time::option")]
    #[schema(value_type = Option<String>)]
    pub end_time: Option<Time>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default, with = "crate::datetime::calendar_date::option")]
    pub invitation_deadline: Option<Date>,
    pub address: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub payment_provider_id: Option<i32>,
    pub payment_identifier: Option<String>,
    pub payment_requested_amount: Option<f64>,
    pub payment_per_person: Option<bool>,
    pub playlist_url: Option<String>,
    pub playlist_provider: Option<String>,
    pub enabled_features: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventPatchPayload {
    pub name_event: Option<String>,
    pub description: Option<String>,
    #[serde(default, with = "crate::datetime::calendar_date::option")]
    pub date_event: Option<Date>,
    #[serde(default, with = "crate::datetime::wall_time::option")]
    #[schema(value_type = Option<String>)]
    pub start_time: Option<Time>,
    pub timezone: Option<String>,
    #[serde(default, with = "date_patch", skip_serializing_if = "Option::is_none")]
    pub end_date: Option<Option<Date>>,
    #[serde(default, with = "time_patch", skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Option<String>>)]
    pub end_time: Option<Option<Time>>,
    #[serde(default, with = "date_patch", skip_serializing_if = "Option::is_none")]
    pub invitation_deadline: Option<Option<Date>>,
    pub address: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub payment_provider_id: Option<i32>,
    pub payment_identifier: Option<String>,
    pub payment_requested_amount: Option<f64>,
    pub payment_per_person: Option<bool>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_patch_field",
        serialize_with = "serialize_optional_patch_field",
        skip_serializing_if = "Option::is_none"
    )]
    pub playlist_url: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_patch_field",
        serialize_with = "serialize_optional_patch_field",
        skip_serializing_if = "Option::is_none"
    )]
    pub playlist_provider: Option<Option<String>>,
    pub enabled_features: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct EventItemView {
    pub event_id: i64,
    pub item_id: i64,
    pub type_id: i64,
    pub type_name: String,
    pub name_item: String,
    pub max_quantity: i32,
    pub reserved_quantity: i32,
    pub unit_label: String,
    pub item_kind: String,
    pub created_by_email: Option<String>,
    pub created_by_handle: Option<String>,
    pub created_by_avatar_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventExpensePayload {
    pub title: String,
    pub amount_cents: i64,
    pub paid_by_user_id: Option<i64>,
    pub note: Option<String>,
    #[serde(default, with = "crate::datetime::utc_timestamp::option")]
    pub expense_date: Option<OffsetDateTime>,
    pub participant_user_ids: Vec<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventExpenseParticipantView {
    pub user_id: i64,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventExpenseView {
    pub expense_id: i64,
    pub event_id: i64,
    pub paid_by_user_id: i64,
    pub paid_by_handle: Option<String>,
    pub paid_by_avatar_url: Option<String>,
    pub title: String,
    pub amount_cents: i64,
    pub note: Option<String>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub expense_date: OffsetDateTime,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub created_at: OffsetDateTime,
    pub participants: Vec<EventExpenseParticipantView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventExpenseBalanceView {
    pub user_id: i64,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    pub paid_cents: i64,
    pub owed_cents: i64,
    pub balance_cents: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventExpenseSettlementView {
    pub from_user_id: i64,
    pub from_handle: Option<String>,
    pub to_user_id: i64,
    pub to_handle: Option<String>,
    pub amount_cents: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventExpensesSummaryView {
    pub currency: String,
    pub total_expenses_cents: i64,
    pub balances: Vec<EventExpenseBalanceView>,
    pub settlements: Vec<EventExpenseSettlementView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventItemAttachPayload {
    pub item_id: i64,
    pub max_quantity: i32,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventItemReservationPayload {
    pub quantity: i32,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventCustomItemPayload {
    pub name_item: String,
    pub max_quantity: i32,
    pub unit_label: Option<String>,
    pub item_kind: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct Invitation {
    pub invitation_id: Option<i64>,
    pub event_id: i64,
    pub user_id: Option<i64>,
    pub email: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    pub status: String,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub date_invi: OffsetDateTime,
    pub event_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct InvitationPayload {
    #[serde(alias = "email", alias = "handle")]
    pub identifier: String,
    pub status: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct InvitationPatchPayload {
    pub status: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct Friend {
    pub email: String,
    pub handle: String,
    pub avatar_url: Option<String>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub since: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct FriendSearchResult {
    pub email: Option<String>,
    pub handle: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct FriendRequestPayload {
    #[serde(alias = "email", alias = "handle")]
    pub identifier: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct FriendRequestActionPayload {
    pub status: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct FriendRequest {
    pub id: i64,
    pub sender_email: String,
    pub sender_handle: String,
    pub sender_avatar_url: Option<String>,
    pub receiver_email: String,
    pub receiver_handle: String,
    pub receiver_avatar_url: Option<String>,
    pub status: String,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct ItemContribution {
    pub item_id: i64,
    pub quantity: i32,
    pub email: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventPollCreatePayload {
    pub question: String,
    pub options: Vec<String>,
    pub duration_minutes: i64,
    pub allow_multiple: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EventPollVotePayload {
    pub option_ids: Vec<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PollOptionVoter {
    pub email: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PollOptionView {
    pub option_id: i64,
    pub label: String,
    pub vote_count: i64,
    pub voters: Vec<PollOptionVoter>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PollView {
    pub poll_id: i64,
    pub event_id: i64,
    pub question: String,
    pub allow_multiple: bool,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub expires_at: OffsetDateTime,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub created_at: OffsetDateTime,
    pub created_by_email: Option<String>,
    pub options: Vec<PollOptionView>,
    pub my_votes: Vec<i64>,
    pub total_votes: i64,
    pub has_expired: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct PaymentProvider {
    pub provider_id: i32,
    pub provider_name: String,
    pub url_template: String,
    pub validation_regex: String,
    pub is_active: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PaymentProviderPayload {
    pub provider_name: String,
    pub url_template: String,
    pub validation_regex: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DeviceRegisterPayload {
    /// Web v1 only. Random UUIDv4 per browser session, reused on device refresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_binding: Option<uuid::Uuid>,
    /// Device identifier: FCM registration token or Firebase Installation ID
    pub token: String,
    /// Identifier kind: "token" (FCM registration token, default) or "fid"
    /// (Firebase Installation ID for direct-send)
    pub kind: Option<String>,
    /// Device platform: ios, android, or web
    pub platform: String,
    /// Preferred language (for example: fr-FR)
    pub locale: Option<String>,
    /// Application version for diagnostics
    pub app_version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DeviceRefreshPayload {
    /// Web v1 only. Random UUIDv4 per browser session, reused on device refresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_binding: Option<uuid::Uuid>,
    pub old_token: String,
    pub new_token: String,
    /// Identifier kind for new_token: "token" (default) or "fid"
    pub kind: Option<String>,
    pub platform: Option<String>,
    pub locale: Option<String>,
    pub app_version: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct DeviceDeletePayload {
    pub token: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PaymentProviderPatchPayload {
    pub provider_name: Option<String>,
    pub url_template: Option<String>,
    pub validation_regex: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ShareTokenResponse {
    pub token: String,
    pub event_id: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ShareClaimPayload {
    pub token: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ShareClaimResponse {
    pub event: Event,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct AddressSuggestion {
    pub label: String,
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct HandleAvailabilityResponse {
    pub available: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct HandleUpdatePayload {
    pub handle: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct QRCodeGenerateResponse {
    pub qr_token: String,
    pub event_id: i64,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub generated_at: OffsetDateTime,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub expires_at: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct QRCodeScanPayload {
    pub token: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct QRCodeScanResponse {
    pub success: bool,
    pub status: String,
    pub user_email: Option<String>,
    pub user_handle: Option<String>,
    pub user_avatar_url: Option<String>,
    #[serde(default, with = "crate::datetime::utc_timestamp::option")]
    pub scanned_at: Option<OffsetDateTime>,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct QRCodeStatsResponse {
    pub total_invited: i64,
    pub total_checked_in: i64,
    pub pending_checkins: i64,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CarpoolPayload {
    pub origin: String,
    pub origin_latitude: Option<f64>,
    pub origin_longitude: Option<f64>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub depart_at: OffsetDateTime,
    pub seats_total: i32,
    pub notes: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CarpoolPatchPayload {
    pub origin: Option<String>,
    pub origin_latitude: Option<f64>,
    pub origin_longitude: Option<f64>,
    #[serde(default, with = "crate::datetime::utc_timestamp::option")]
    pub depart_at: Option<OffsetDateTime>,
    pub seats_total: Option<i32>,
    pub notes: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct Carpool {
    pub carpool_id: i64,
    pub event_id: i64,
    pub driver_id: i64,
    pub origin: String,
    pub origin_latitude: Option<f64>,
    pub origin_longitude: Option<f64>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub depart_at: OffsetDateTime,
    pub seats_total: i32,
    pub seats_taken: i32,
    pub notes: Option<String>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub created_at: OffsetDateTime,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct CarpoolPassenger {
    pub user_id: i64,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub joined_at: OffsetDateTime,
}

#[derive(Debug, Serialize, Deserialize, ToSchema, FromRow)]
pub struct CarpoolView {
    pub carpool_id: i64,
    pub event_id: i64,
    pub driver_id: i64,
    pub driver_handle: Option<String>,
    pub driver_avatar_url: Option<String>,
    pub origin: String,
    pub origin_latitude: Option<f64>,
    pub origin_longitude: Option<f64>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub depart_at: OffsetDateTime,
    pub seats_total: i32,
    pub seats_taken: i32,
    pub notes: Option<String>,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub created_at: OffsetDateTime,
    #[serde(with = "crate::datetime::utc_timestamp")]
    pub updated_at: OffsetDateTime,
    pub passengers: Vec<CarpoolPassenger>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CarpoolJoinResponse {
    pub success: bool,
    pub seats_taken: i32,
    pub seats_total: i32,
    pub message: String,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CarpoolLeaveResponse {
    pub success: bool,
    pub seats_taken: i32,
    pub seats_total: i32,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::{
        CarpoolPatchPayload, EventPatchPayload, InvitationPayload, LoginPayload, OAuthPayload,
    };

    #[test]
    fn login_payload_accepts_email_and_handle_aliases() {
        let email_payload: LoginPayload = serde_json::from_value(serde_json::json!({
            "email": "user@example.com",
            "password": "secret"
        }))
        .expect("email payload");
        assert_eq!(email_payload.identifier, "user@example.com");

        let handle_payload: LoginPayload = serde_json::from_value(serde_json::json!({
            "handle": "party_handle",
            "password": "secret"
        }))
        .expect("handle payload");
        assert_eq!(handle_payload.identifier, "party_handle");
    }

    #[test]
    fn invitation_payload_accepts_email_and_handle_aliases() {
        let email_payload: InvitationPayload = serde_json::from_value(serde_json::json!({
            "email": "guest@example.com"
        }))
        .expect("email payload");
        assert_eq!(email_payload.identifier, "guest@example.com");

        let handle_payload: InvitationPayload = serde_json::from_value(serde_json::json!({
            "handle": "guest_handle"
        }))
        .expect("handle payload");
        assert_eq!(handle_payload.identifier, "guest_handle");
    }

    #[test]
    fn oauth_payload_accepts_snake_case_and_camel_case_tokens() {
        let payload: OAuthPayload = serde_json::from_value(serde_json::json!({
            "id_token": "id-token",
            "accessToken": "access-token",
            "email": "user@example.com",
            "name": "User"
        }))
        .expect("oauth payload");

        assert_eq!(payload.id_token.as_deref(), Some("id-token"));
        assert_eq!(payload.access_token.as_deref(), Some("access-token"));
        assert_eq!(payload.email.as_deref(), Some("user@example.com"));
        assert_eq!(payload.name.as_deref(), Some("User"));
    }

    #[test]
    fn event_patch_payload_preserves_missing_vs_null_optional_fields() {
        let missing: EventPatchPayload = serde_json::from_value(serde_json::json!({
            "name_event": "Party"
        }))
        .expect("missing payload");
        assert!(missing.playlist_url.is_none());
        assert!(missing.playlist_provider.is_none());

        let clear: EventPatchPayload = serde_json::from_value(serde_json::json!({
            "playlist_url": null,
            "playlist_provider": null,
            "end_date": null
        }))
        .expect("clear payload");
        assert_eq!(clear.playlist_url, Some(None));
        assert_eq!(clear.playlist_provider, Some(None));
        assert_eq!(clear.end_date, Some(None));
    }

    #[test]
    fn event_patch_round_trips_calendar_dates_and_fractional_times() {
        let json = serde_json::json!({
            "date_event": "2028-02-29",
            "start_time": "08:09:10",
            "end_date": "2028-03-01",
            "end_time": "11:12:13.120",
            "invitation_deadline": null,
        });
        let payload: EventPatchPayload = serde_json::from_value(json.clone()).unwrap();
        let actual = serde_json::to_value(payload).unwrap();
        for field in [
            "date_event",
            "start_time",
            "end_date",
            "end_time",
            "invitation_deadline",
        ] {
            assert_eq!(actual[field], json[field]);
        }
        assert!(
            serde_json::from_value::<EventPatchPayload>(
                serde_json::json!({"date_event": "2027-02-29"})
            )
            .is_err()
        );
    }

    #[test]
    fn carpool_timestamp_normalizes_supplied_offset_to_utc() {
        let payload: CarpoolPatchPayload = serde_json::from_value(serde_json::json!({
            "depart_at": "2026-10-25T02:30:00+02:00",
        }))
        .unwrap();
        let json = serde_json::to_value(payload).unwrap();
        assert_eq!(json["depart_at"], "2026-10-25T00:30:00Z");
    }

    #[test]
    fn event_patch_payload_serialization_omits_missing_and_keeps_nulls() {
        let payload = EventPatchPayload {
            name_event: None,
            description: None,
            date_event: None,
            start_time: None,
            timezone: None,
            end_date: Some(None),
            end_time: None,
            invitation_deadline: None,
            address: None,
            latitude: None,
            longitude: None,
            payment_provider_id: None,
            payment_identifier: None,
            payment_requested_amount: None,
            payment_per_person: None,
            playlist_url: Some(None),
            playlist_provider: None,
            enabled_features: None,
        };

        let json = serde_json::to_value(&payload).expect("serialize payload");
        assert!(json.get("playlist_url").is_some());
        assert!(json.get("playlist_url").expect("playlist_url").is_null());
        assert!(json.get("playlist_provider").is_none());
        assert!(json.get("end_time").is_none());
    }
}

/// Only native clients receive refresh credentials; browsers keep cookie sessions.
#[derive(Deserialize, ToSchema)]
pub struct RefreshSessionPayload {
    pub refresh_token: Option<String>,
}
