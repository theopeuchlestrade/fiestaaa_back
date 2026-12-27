use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use futures_util::{StreamExt, stream};
use log::{debug, info, warn};
use redis::Client as RedisClient;
use serde::Deserialize;
use serde_json::Value;
use sqlx::{FromRow, Pool, Postgres, Row};
use tokio::sync::OnceCell;
use tokio::time::{Duration, interval};
use yup_oauth2::{
    DefaultHyperClientBuilder, HyperClientBuilder, ServiceAccountAuthenticator, ServiceAccountKey,
    authenticator::Authenticator,
};

use crate::observability;

const FCM_ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send";
const FCM_V1_BASE: &str = "https://fcm.googleapis.com/v1";
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";

#[derive(Debug, Deserialize)]
struct ServiceAccountProject {
    project_id: Option<String>,
}
#[derive(Clone)]
pub struct NotificationService {
    pub server_key: Option<String>,
    legacy_endpoint: String,
    v1_endpoint_base: String,
    pub redis_client: Option<RedisClient>,
    pub http_client: reqwest::Client,
    pub default_dedup_ttl_seconds: u64,
    pub fcm_project_id: Option<String>,
    fcm_token_provider: Option<Arc<FcmTokenProvider>>,
}

pub struct NotificationMessage<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub data: Value,
}

pub struct NotificationRequest<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub data: Value,
    pub dedup_base_key: Option<&'a str>,
    pub dedup_ttl: Option<u64>,
}

/// Provider acceptance is not proof of presentation on a phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryOutcome {
    NoActiveDevice,
    Throttled,
    NotConfigured,
    ProviderAccepted,
    ProviderAcknowledged,
    InvalidDevice,
    ProviderRejected,
}

impl DeliveryOutcome {
    fn completed(self) -> bool {
        self != Self::ProviderRejected
    }

    fn label(self) -> &'static str {
        match self {
            Self::NoActiveDevice => "no_active_device",
            Self::Throttled => "throttled",
            Self::NotConfigured => "not_configured",
            Self::ProviderAccepted => "provider_accepted",
            Self::ProviderAcknowledged => "provider_http_acknowledged",
            Self::InvalidDevice => "invalid_device",
            Self::ProviderRejected => "provider_rejected",
        }
    }
}

fn notification_kind(data: &Value) -> &'static str {
    match data.get("type").and_then(Value::as_str) {
        Some("invite_received") => "invite_received",
        Some("invite_response") => "invite_response",
        Some("poll_created") => "poll_created",
        Some("event_updated") => "event_updated",
        Some("friend_request") => "friend_request",
        Some("friend_response") => "friend_response",
        _ => "other",
    }
}

/// Kind of a device identifier stored in `user_devices`.
///
/// `Token` is a classic FCM registration token, `Fid` a Firebase Installation
/// ID used for direct-send. The FCM v1 send API addresses them with the
/// matching message field (`token` vs `fid`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceTokenKind {
    Token,
    Fid,
}

impl DeviceTokenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Token => "token",
            Self::Fid => "fid",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "fid" => Self::Fid,
            _ => Self::Token,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().as_str() {
            "token" => Some(Self::Token),
            "fid" => Some(Self::Fid),
            _ => None,
        }
    }
}

/// A device identifier together with its kind, as stored in `user_devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceToken {
    pub value: String,
    pub kind: DeviceTokenKind,
}

impl DeviceToken {
    pub fn fcm(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            kind: DeviceTokenKind::Token,
        }
    }

    pub fn fid(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            kind: DeviceTokenKind::Fid,
        }
    }
}

pub struct NotificationTarget {
    pub tokens: Vec<DeviceToken>,
    pub dedup_key: Option<String>,
    pub dedup_ttl: Option<u64>,
}

#[derive(Debug, FromRow)]
struct NotificationOutboxRow {
    id: i64,
    user_id: i64,
    title: String,
    body: String,
    data: Value,
    attempts: i32,
}

pub struct NotificationOutboxWorker {
    db: Pool<Postgres>,
    service: NotificationService,
}

impl NotificationOutboxWorker {
    pub fn new(db: Pool<Postgres>, service: NotificationService) -> Self {
        Self { db, service }
    }

    pub fn start(self) {
        if !self.service.is_enabled() {
            return;
        }
        tokio::spawn(async move {
            let mut ticker = interval(Duration::from_secs(2));
            loop {
                ticker.tick().await;
                if let Err(error) = self.process_batch().await {
                    warn!("notification outbox worker failed: {error}");
                    observability::record_push_error("outbox_worker_failure");
                }
            }
        });
    }

    /// Process one bounded batch; the periodic worker and isolated tests share this path.
    pub async fn process_batch(&self) -> Result<(), sqlx::Error> {
        let rows = sqlx::query_as::<_, NotificationOutboxRow>(
            "WITH purged AS (
                 DELETE FROM notification_outbox
                 WHERE status IN ('sent', 'dead')
                   AND COALESCE(sent_at, created_at) < NOW() - INTERVAL '30 days'
             ),
             picked AS (
                 SELECT id
                 FROM notification_outbox
                 WHERE (
                         status IN ('pending', 'retry')
                         AND available_at <= NOW()
                     )
                     OR (
                         status = 'processing'
                         AND locked_at < NOW() - INTERVAL '5 minutes'
                     )
                 ORDER BY id
                 FOR UPDATE SKIP LOCKED
                 LIMIT 20
             )
             UPDATE notification_outbox outbox
             SET status = 'processing',
                 attempts = outbox.attempts + 1,
                 locked_at = NOW()
             FROM picked
             WHERE outbox.id = picked.id
             RETURNING outbox.id,
                       outbox.user_id,
                       outbox.title,
                       outbox.body,
                       outbox.data,
                       outbox.attempts",
        )
        .fetch_all(&self.db)
        .await?;

        stream::iter(rows)
            .for_each_concurrent(8, |row| async move {
                self.deliver_row(row).await;
            })
            .await;
        Ok(())
    }

    async fn deliver_row(&self, row: NotificationOutboxRow) {
        // Recheck direct-contact permissions at delivery, including queued notifications.
        let allowed = sqlx::query_scalar::<_, bool>("SELECT CASE
          WHEN $2->>'type' IN ('friend_request','friend_response') THEN EXISTS(SELECT 1 FROM friend_requests f WHERE f.id=($2->>'request_id')::bigint AND NOT fiestaaa_contact_blocked(f.sender_id,f.receiver_id))
          WHEN $2->>'type'='invite_received' THEN EXISTS(SELECT 1 FROM events e JOIN invitations i ON i.event_id=e.event_id WHERE e.event_id=($2->>'event_id')::bigint AND i.user_id=$1 AND i.status<>'Expired' AND NOT fiestaaa_contact_blocked(e.owner_user_id,$1))
          WHEN $2->>'type'='invite_response' THEN EXISTS(SELECT 1 FROM events e WHERE e.event_id=($2->>'event_id')::bigint AND e.owner_user_id=$1 AND NOT EXISTS(SELECT 1 FROM users u WHERE fiestaaa_email_matches(u.email_lookup_hash,$2->>'user_email') AND fiestaaa_contact_blocked($1,u.id)))
          WHEN $2->>'type'='poll_created' THEN EXISTS(SELECT 1 FROM event_polls p JOIN invitations i ON i.event_id=p.event_id WHERE p.poll_id=($2->>'poll_id')::bigint AND p.event_id=($2->>'event_id')::bigint AND i.user_id=$1 AND i.status='Accepted' AND p.created_by<>$1)
          ELSE TRUE END").bind(row.user_id).bind(&row.data).fetch_one(&self.db).await;
        match allowed {
            Ok(true) => {}
            Ok(false) => {
                let _=sqlx::query("UPDATE notification_outbox SET status='dead',last_error='contact_unavailable',locked_at=NULL WHERE id=$1").bind(row.id).execute(&self.db).await;
                return;
            }
            Err(_) => {
                self.retry_row(row.id, row.attempts, "contact_check_unavailable")
                    .await;
                return;
            }
        }

        let tokens = match tokens_by_user_ids(&self.db, &[row.user_id]).await {
            Ok(mut tokens) => tokens.remove(&row.user_id).unwrap_or_default(),
            Err(_) => {
                self.retry_row(row.id, row.attempts, "device_lookup_failed")
                    .await;
                return;
            }
        };
        let device_count = tokens.len();
        let kind = notification_kind(&row.data);
        let delivered = self
            .service
            .send_to_tokens_diagnosed(
                &self.db,
                NotificationTarget {
                    tokens,
                    dedup_key: None,
                    dedup_ttl: None,
                },
                &NotificationMessage {
                    title: &row.title,
                    body: &row.body,
                    data: row.data,
                },
            )
            .await;
        info!(
            "push_attempt outbox_id={} kind={} attempt={} devices={} outcome={}",
            row.id,
            kind,
            row.attempts,
            device_count,
            delivered.label()
        );
        if delivered.completed() {
            if let Err(error) = sqlx::query(
                "UPDATE notification_outbox
                 SET status = 'sent', sent_at = NOW(), locked_at = NULL, last_error = NULL
                 WHERE id = $1",
            )
            .bind(row.id)
            .execute(&self.db)
            .await
            {
                warn!("failed to mark outbox row {} as sent: {error}", row.id);
            }
        } else {
            self.retry_row(row.id, row.attempts, "push delivery failed")
                .await;
        }
    }

    async fn retry_row(&self, id: i64, attempts: i32, error: &str) {
        let status = if attempts >= 8 { "dead" } else { "retry" };
        info!("push_retry outbox_id={id} attempt={attempts} status={status} reason={error}");
        let delay_seconds = 2_i64.pow(attempts.clamp(1, 10) as u32).min(3600);
        if let Err(update_error) = sqlx::query(
            "UPDATE notification_outbox
             SET status = $2,
                 available_at = NOW() + make_interval(secs => $3),
                 locked_at = NULL,
                 last_error = $4
             WHERE id = $1",
        )
        .bind(id)
        .bind(status)
        .bind(delay_seconds as f64)
        .bind(error.chars().take(500).collect::<String>())
        .execute(&self.db)
        .await
        {
            warn!("failed to reschedule outbox row {id}: {update_error}");
        }
        observability::record_push_error(if status == "dead" {
            "outbox_dead"
        } else {
            "outbox_retry"
        });
    }
}

type FcmAuthenticator = Authenticator<<DefaultHyperClientBuilder as HyperClientBuilder>::Connector>;

struct FcmTokenProvider {
    key: ServiceAccountKey,
    authenticator: OnceCell<FcmAuthenticator>,
}

impl FcmTokenProvider {
    async fn access_token(&self) -> Option<String> {
        let authenticator = self
            .authenticator
            .get_or_try_init(|| async {
                ServiceAccountAuthenticator::builder(self.key.clone())
                    .with_timeout(Duration::from_secs(10))
                    .build()
                    .await
            })
            .await
            .ok()?;
        let token = authenticator.token(&[FCM_SCOPE]).await.ok()?;
        token.token().map(str::to_owned)
    }
}

struct FcmV1Context<'a> {
    db: &'a Pool<Postgres>,
    project_id: &'a str,
    provider: Arc<FcmTokenProvider>,
}

impl NotificationService {
    pub fn new(
        server_key: Option<String>,
        service_account_path: Option<String>,
        fcm_project_id: Option<String>,
        redis_client: Option<RedisClient>,
        http_client: reqwest::Client,
        default_dedup_ttl_seconds: u64,
    ) -> Self {
        let fcm_token_provider = service_account_path.as_ref().and_then(|path| {
            let load_key = || -> Result<ServiceAccountKey, Box<dyn std::error::Error>> {
                Ok(serde_json::from_reader(fs::File::open(path)?)?)
            };
            match load_key() {
                Ok(key) => Some(Arc::new(FcmTokenProvider {
                    key,
                    authenticator: OnceCell::new(),
                })),
                Err(err) => {
                    warn!("failed to load FCM service account: {err}");
                    observability::record_push_error("service_account_load_failed");
                    observability::capture_message(
                        sentry::Level::Error,
                        &format!("failed to load FCM service account: {err}"),
                    );
                    None
                }
            }
        });

        let derived_project_id = if fcm_project_id.is_none() {
            service_account_path
                .as_ref()
                .and_then(|path| fs::read_to_string(path).ok())
                .and_then(|txt| serde_json::from_str::<ServiceAccountProject>(&txt).ok())
                .and_then(|sa| sa.project_id)
        } else {
            fcm_project_id.clone()
        };

        Self {
            legacy_endpoint: FCM_ENDPOINT.to_string(),
            v1_endpoint_base: FCM_V1_BASE.to_string(),
            server_key,
            redis_client,
            http_client,
            default_dedup_ttl_seconds,
            fcm_project_id: derived_project_id,
            fcm_token_provider,
        }
    }

    /// Inject loopback transports for isolated protocol tests. Production callers
    /// use `new`, which retains the official Firebase endpoints.
    #[doc(hidden)]
    pub fn with_test_endpoints(mut self, legacy: String, v1_base: String) -> Self {
        self.legacy_endpoint = legacy;
        self.v1_endpoint_base = v1_base;
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.server_key.is_some()
            || (self.fcm_token_provider.is_some() && self.fcm_project_id.is_some())
    }

    pub async fn send_to_tokens(
        &self,
        db: &Pool<Postgres>,
        target: NotificationTarget,
        message: &NotificationMessage<'_>,
    ) -> bool {
        self.send_to_tokens_diagnosed(db, target, message)
            .await
            .completed()
    }

    pub async fn send_to_tokens_diagnosed(
        &self,
        db: &Pool<Postgres>,
        target: NotificationTarget,
        message: &NotificationMessage<'_>,
    ) -> DeliveryOutcome {
        if target.tokens.is_empty() {
            return DeliveryOutcome::NoActiveDevice;
        }

        let ttl = target.dedup_ttl.unwrap_or(self.default_dedup_ttl_seconds);
        if let Some(key) = target.dedup_key.as_ref()
            && self.is_throttled(key, ttl).await
        {
            return DeliveryOutcome::Throttled;
        }

        if let (Some(project_id), Some(provider)) =
            (&self.fcm_project_id, self.fcm_token_provider.as_ref())
        {
            let ctx = FcmV1Context {
                db,
                project_id,
                provider: provider.clone(),
            };
            let mut outcome = DeliveryOutcome::InvalidDevice;
            for tok in target.tokens {
                let next = self.send_v1(&ctx, &tok, message).await;
                if next == DeliveryOutcome::ProviderRejected
                    || outcome == DeliveryOutcome::ProviderRejected
                {
                    outcome = DeliveryOutcome::ProviderRejected;
                } else if next == DeliveryOutcome::ProviderAccepted {
                    outcome = next;
                }
            }
            return outcome;
        }

        if self.server_key.is_none() {
            return DeliveryOutcome::NotConfigured;
        }

        let payload = legacy_payload(&target.tokens, message);

        let auth_header = format!("key={}", self.server_key.as_ref().unwrap());
        let response = self
            .http_client
            .post(&self.legacy_endpoint)
            .header("Authorization", auth_header)
            .json(&payload)
            .send()
            .await;

        let resp = match response {
            Ok(resp) => resp,
            Err(_) => {
                warn!("push_provider protocol=legacy outcome=transport_failure");
                observability::record_push_error("legacy_transport_failure");
                observability::capture_message(
                    sentry::Level::Error,
                    "push legacy transport failure",
                );
                return DeliveryOutcome::ProviderRejected;
            }
        };

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        let parsed = serde_json::from_str::<FcmResponse>(&body_text);
        match parsed {
            Ok(body) => {
                if status.is_client_error() || status.is_server_error() {
                    warn!(
                        "FCM responded with status {} (success {:?}, failure {:?})",
                        status, body.success, body.failure
                    );
                    observability::record_push_error("legacy_provider_failure");
                } else {
                    debug!(
                        "FCM responded with status {} (success {:?}, failure {:?})",
                        status, body.success, body.failure
                    );
                }

                if let Err(err) = handle_invalid_tokens(db, &target.tokens, &body).await {
                    warn!("failed to prune invalid FCM tokens: {err}");
                    observability::record_push_error("legacy_invalid_token_prune_failed");
                }
                if status.is_success() {
                    if body.failure == Some(0)
                        && body.success.and_then(|count| usize::try_from(count).ok())
                            == Some(target.tokens.len())
                    {
                        DeliveryOutcome::ProviderAccepted
                    } else {
                        DeliveryOutcome::ProviderAcknowledged
                    }
                } else {
                    DeliveryOutcome::ProviderRejected
                }
            }
            Err(err) => {
                let _ = err;
                warn!(
                    "push_provider protocol=legacy status={} outcome=response_parse_failure",
                    status
                );
                observability::record_push_error("legacy_response_parse_failure");
                if status.is_success() {
                    DeliveryOutcome::ProviderAcknowledged
                } else {
                    DeliveryOutcome::ProviderRejected
                }
            }
        }
    }

    async fn send_v1(
        &self,
        ctx: &FcmV1Context<'_>,
        token: &DeviceToken,
        message: &NotificationMessage<'_>,
    ) -> DeliveryOutcome {
        let url = format!(
            "{}/projects/{}/messages:send",
            self.v1_endpoint_base, ctx.project_id
        );
        let access = match ctx.provider.access_token().await {
            Some(token) => token,
            None => {
                warn!("push_provider protocol=v1 outcome=authentication_failure");
                observability::record_push_error("v1_auth_token_failure");
                observability::capture_message(
                    sentry::Level::Error,
                    "push v1 authentication failure",
                );
                return DeliveryOutcome::ProviderRejected;
            }
        };

        let payload = fcm_v1_payload(token, message);

        let resp = match self
            .http_client
            .post(url)
            .bearer_auth(access)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => {
                warn!("push_provider protocol=v1 outcome=transport_failure");
                observability::record_push_error("v1_transport_failure");
                observability::capture_message(sentry::Level::Error, "push v1 transport failure");
                return DeliveryOutcome::ProviderRejected;
            }
        };

        let status = resp.status();
        let body_txt = resp.text().await.unwrap_or_default();
        info!(
            "push_provider protocol=v1 status={} outcome={}",
            status,
            if status.is_success() {
                "provider_accepted"
            } else {
                "provider_rejected"
            }
        );
        if !status.is_success() {
            observability::record_push_error("v1_provider_failure");
        }

        if status == reqwest::StatusCode::NOT_FOUND
            || body_txt.contains("UNREGISTERED")
            || body_txt.contains("INVALID_ARGUMENT")
        {
            let _ = sqlx::query(
                "UPDATE user_devices
                 SET disabled_at = NOW()
                 WHERE fiestaaa_lookup_matches(fcm_token_lookup_hash, $1)",
            )
            .bind(&token.value)
            .execute(ctx.db)
            .await;
            return DeliveryOutcome::InvalidDevice;
        }
        if status.is_success() {
            DeliveryOutcome::ProviderAccepted
        } else {
            DeliveryOutcome::ProviderRejected
        }
    }

    async fn is_throttled(&self, key: &str, ttl_seconds: u64) -> bool {
        if let Some(client) = self.redis_client.as_ref()
            && let Ok(mut conn) = client.get_multiplexed_async_connection().await
        {
            let inserted: redis::RedisResult<Option<String>> = redis::cmd("SET")
                .arg(key)
                .arg("1")
                .arg("NX")
                .arg("EX")
                .arg(ttl_seconds.max(1))
                .query_async(&mut conn)
                .await;
            match inserted {
                Ok(Some(_)) => return false,
                Ok(None) => return true,
                Err(err) => {
                    warn!("redis throttle error: {err}");
                    observability::record_push_error("throttle_redis_error");
                    return false;
                }
            }
        }
        false
    }
}

fn data_to_string_map(data: &Value) -> HashMap<String, String> {
    match data {
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                let s = if let Some(str_val) = v.as_str() {
                    str_val.to_string()
                } else {
                    v.to_string()
                };
                (k.clone(), s)
            })
            .collect(),
        _ => HashMap::new(),
    }
}

fn legacy_payload(tokens: &[DeviceToken], message: &NotificationMessage<'_>) -> Value {
    let registration_ids: Vec<&str> = tokens.iter().map(|t| t.value.as_str()).collect();
    serde_json::json!({
        "registration_ids": registration_ids,
        "notification": {
            "title": message.title,
            "body": message.body,
            "sound": "default"
        },
        "data": message.data,
        "priority": "high"
    })
}

fn fcm_v1_payload(token: &DeviceToken, message: &NotificationMessage<'_>) -> Value {
    let mut body = serde_json::json!({
        "notification": {
            "title": message.title,
            "body": message.body
        },
        "data": data_to_string_map(&message.data),
        "android": {
            "priority": "HIGH",
            "notification": {
                "channel_id": "fiestaaa_fcm",
                "sound": "default"
            }
        },
        "apns": {
            "headers": {
                "apns-priority": "10",
                "apns-push-type": "alert"
            },
            "payload": {
                "aps": {
                    "alert": {
                        "title": message.title,
                        "body": message.body
                    },
                    "sound": "default"
                }
            }
        }
    });
    // Address the message with the field matching the identifier kind:
    // classic FCM registration tokens use "token", Firebase Installation
    // IDs use "fid" (direct-send).
    if let Some(obj) = body.as_object_mut() {
        obj.insert(
            token.kind.as_str().to_string(),
            Value::String(token.value.clone()),
        );
    }
    serde_json::json!({ "message": body })
}

#[derive(Debug, Deserialize)]
struct FcmResponse {
    pub success: Option<i32>,
    pub failure: Option<i32>,
    pub results: Option<Vec<FcmResult>>,
}

#[derive(Debug, Deserialize)]
struct FcmResult {
    pub error: Option<String>,
}

async fn handle_invalid_tokens(
    db: &Pool<Postgres>,
    sent_tokens: &[DeviceToken],
    response: &FcmResponse,
) -> Result<(), sqlx::Error> {
    if let Some(results) = response.results.as_ref() {
        let mut invalid: Vec<String> = Vec::new();
        for (idx, result) in results.iter().enumerate() {
            let Some(error) = result.error.as_deref() else {
                continue;
            };

            if matches!(
                error,
                "NotRegistered" | "InvalidRegistration" | "MissingRegistration"
            ) && let Some(tok) = sent_tokens.get(idx)
            {
                invalid.push(tok.value.clone());
            }
        }

        if !invalid.is_empty() {
            sqlx::query(
                "UPDATE user_devices
                 SET disabled_at = NOW()
                 WHERE fcm_token_lookup_hash = ANY(
                    ARRAY(SELECT fiestaaa_lookup_text(value) FROM unnest($1::text[]) AS value)
                 )",
            )
            .bind(&invalid)
            .execute(db)
            .await?;
        }
    }
    Ok(())
}

pub async fn find_user_id_by_email(
    db: &Pool<Postgres>,
    email: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar::<_, i64>(
        "SELECT id FROM users WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind(email)
    .fetch_optional(db)
    .await
}

pub async fn tokens_by_user_ids(
    db: &Pool<Postgres>,
    user_ids: &[i64],
) -> Result<HashMap<i64, Vec<DeviceToken>>, sqlx::Error> {
    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let rows = sqlx::query(
        "SELECT user_id, fiestaaa_decrypt_text(fcm_token_ciphertext) AS fcm_token, token_kind
         FROM user_devices
         WHERE disabled_at IS NULL AND user_id = ANY($1)",
    )
    .bind(user_ids)
    .fetch_all(db)
    .await?;

    let mut map: HashMap<i64, Vec<DeviceToken>> = HashMap::new();
    for row in rows {
        let user_id: i64 = row.get("user_id");
        let value: String = row.get("fcm_token");
        let kind: String = row.get("token_kind");
        map.entry(user_id).or_default().push(DeviceToken {
            value,
            kind: DeviceTokenKind::from_db(&kind),
        });
    }
    Ok(map)
}

pub async fn notify_users(
    service: &NotificationService,
    db: &Pool<Postgres>,
    user_ids: &[i64],
    request: NotificationRequest<'_>,
) {
    let NotificationRequest {
        title,
        body,
        data,
        dedup_base_key,
        dedup_ttl,
    } = request;
    let dedup_ttl = dedup_ttl.unwrap_or(service.default_dedup_ttl_seconds);

    for user_id in user_ids {
        let dedup_key = dedup_base_key.map(|base| format!("{base}:{user_id}"));
        if let Err(error) = sqlx::query(
            "INSERT INTO notification_outbox (
                 user_id, title, body, data, dedup_key, dedup_expires_at
             )
             VALUES (
                 $1, $2, $3, $4, $5,
                 CASE WHEN $5::TEXT IS NULL
                      THEN NULL
                      ELSE NOW() + make_interval(secs => $6::DOUBLE PRECISION)
                 END
             )
             ON CONFLICT (dedup_key) WHERE dedup_key IS NOT NULL DO UPDATE
             SET user_id = EXCLUDED.user_id,
                 title = EXCLUDED.title,
                 body = EXCLUDED.body,
                 data = EXCLUDED.data,
                 status = 'pending',
                 attempts = 0,
                 available_at = NOW(),
                 locked_at = NULL,
                 sent_at = NULL,
                 last_error = NULL,
                 created_at = NOW(),
                 dedup_expires_at = EXCLUDED.dedup_expires_at
             WHERE notification_outbox.dedup_expires_at IS NULL
                OR notification_outbox.dedup_expires_at <= NOW()",
        )
        .bind(user_id)
        .bind(title)
        .bind(body)
        .bind(&data)
        .bind(dedup_key)
        .bind(dedup_ttl as f64)
        .execute(db)
        .await
        {
            warn!("failed to enqueue push notification: {error}");
            observability::record_push_error("outbox_enqueue_failure");
        }
    }
}

pub async fn enqueue_notifications_tx(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    user_ids: &[i64],
    request: NotificationRequest<'_>,
) -> Result<(), sqlx::Error> {
    let dedup_ttl = request.dedup_ttl.unwrap_or(300);
    for user_id in user_ids {
        let dedup_key = request
            .dedup_base_key
            .map(|base| format!("{base}:{user_id}"));
        sqlx::query(
            "INSERT INTO notification_outbox (
                 user_id, title, body, data, dedup_key, dedup_expires_at
             )
             VALUES (
                 $1, $2, $3, $4, $5,
                 CASE WHEN $5::TEXT IS NULL
                      THEN NULL
                      ELSE NOW() + make_interval(secs => $6::DOUBLE PRECISION)
                 END
             )
             ON CONFLICT (dedup_key) WHERE dedup_key IS NOT NULL DO UPDATE
             SET user_id = EXCLUDED.user_id,
                 title = EXCLUDED.title,
                 body = EXCLUDED.body,
                 data = EXCLUDED.data,
                 status = 'pending',
                 attempts = 0,
                 available_at = NOW(),
                 locked_at = NULL,
                 sent_at = NULL,
                 last_error = NULL,
                 created_at = NOW(),
                 dedup_expires_at = EXCLUDED.dedup_expires_at
             WHERE notification_outbox.dedup_expires_at IS NULL
                OR notification_outbox.dedup_expires_at <= NOW()",
        )
        .bind(user_id)
        .bind(request.title)
        .bind(request.body)
        .bind(&request.data)
        .bind(dedup_key)
        .bind(dedup_ttl as f64)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub async fn event_member_user_ids(
    db: &Pool<Postgres>,
    event_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    let owner_id = sqlx::query_scalar::<_, i64>(
        "SELECT owner_user_id
         FROM events
         WHERE event_id = $1",
    )
    .bind(event_id)
    .fetch_optional(db)
    .await?;

    let mut ids = sqlx::query_scalar::<_, i64>(
        "SELECT DISTINCT user_id FROM invitations WHERE event_id = $1 AND status NOT IN ('Declined', 'Expired')",
    )
    .bind(event_id)
    .fetch_all(db)
    .await?;

    if let Some(owner) = owner_id {
        ids.push(owner);
    }

    ids.sort();
    ids.dedup();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fcm_v1_payload_sets_apns_alert_delivery_options() {
        let message = NotificationMessage {
            title: "Nouvelle demande d'ami",
            body: "alice souhaite t'ajouter",
            data: json!({
                "type": "friend_request",
                "request_id": 42
            }),
        };

        let payload = fcm_v1_payload(&DeviceToken::fcm("device-token"), &message);

        assert_eq!(
            payload.pointer("/message/token").and_then(Value::as_str),
            Some("device-token")
        );
        assert_eq!(payload.pointer("/message/fid"), None);
        assert_eq!(
            payload
                .pointer("/message/apns/headers/apns-push-type")
                .and_then(Value::as_str),
            Some("alert")
        );
        assert_eq!(
            payload
                .pointer("/message/apns/headers/apns-priority")
                .and_then(Value::as_str),
            Some("10")
        );
        assert_eq!(
            payload
                .pointer("/message/apns/payload/aps/sound")
                .and_then(Value::as_str),
            Some("default")
        );
        assert_eq!(
            payload
                .pointer("/message/apns/payload/aps/alert/title")
                .and_then(Value::as_str),
            Some("Nouvelle demande d'ami")
        );
        assert_eq!(
            payload
                .pointer("/message/data/request_id")
                .and_then(Value::as_str),
            Some("42")
        );
    }

    #[test]
    fn fcm_v1_payload_addresses_fids_with_the_fid_field() {
        let message = NotificationMessage {
            title: "Titre",
            body: "Corps",
            data: json!({ "type": "event_updated" }),
        };

        let payload = fcm_v1_payload(&DeviceToken::fid("installation-id"), &message);

        assert_eq!(
            payload.pointer("/message/fid").and_then(Value::as_str),
            Some("installation-id")
        );
        assert_eq!(payload.pointer("/message/token"), None);
    }

    #[test]
    fn legacy_payload_sets_default_notification_sound() {
        let message = NotificationMessage {
            title: "Titre",
            body: "Corps",
            data: json!({ "type": "friend_request" }),
        };
        let tokens = vec![DeviceToken::fcm("token-1")];

        let payload = legacy_payload(&tokens, &message);

        assert_eq!(
            payload
                .pointer("/registration_ids/0")
                .and_then(Value::as_str),
            Some("token-1")
        );
        assert_eq!(
            payload
                .pointer("/notification/sound")
                .and_then(Value::as_str),
            Some("default")
        );
        assert_eq!(
            payload.pointer("/priority").and_then(Value::as_str),
            Some("high")
        );
    }
}
