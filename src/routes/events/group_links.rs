//! Account-free responses never touch invitations or the personal share-token flow.
use crate::{
    api_error::{ApiError, ApiResult},
    auth::AuthenticatedUser,
    models::ErrorResponse,
    routes::invitations::invitation_rate_limit_remote,
    security::sha256_hex,
    state::AppState,
};
use actix_web::{HttpRequest, HttpResponse, http::StatusCode, middleware::DefaultHeaders, web};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use utoipa::ToSchema;
use uuid::Uuid;

type Tx = Transaction<'static, Postgres>;

pub fn configure(cfg: &mut web::ServiceConfig) {
    // Headers also apply to malformed requests, authentication failures and unsupported verbs.
    let private = |path: &'static str| {
        web::resource(path)
            .app_data(
                web::JsonConfig::default()
                    .limit(4096)
                    .error_handler(|_, _| invalid().into()),
            )
            .wrap(
                DefaultHeaders::new()
                    .add(("Cache-Control", "private, no-store"))
                    .add(("X-Robots-Tag", "noindex, nofollow, noarchive"))
                    .add(("Referrer-Policy", "no-referrer")),
            )
    };
    cfg.service(
        private("/events/{event_id}/group-link")
            .route(web::get().to(settings))
            .route(web::post().to(enable))
            .route(web::delete().to(revoke)),
    )
    .service(private("/events/{event_id}/group-responses").route(web::get().to(responses)))
    .service(
        private("/events/{event_id}/group-responses/{response_id}/review")
            .route(web::post().to(review)),
    )
    .service(private("/group/preview").route(web::post().to(preview)))
    .service(private("/group/respond").route(web::post().to(respond)))
    .service(private("/group/correct").route(web::post().to(correct)));
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupSettings {
    #[schema(min_length = 1, max_length = 80)]
    label: String,
    /// Explicit approval of the current event date (YYYY-MM-DD).
    date: String,
    #[schema(minimum = 1, maximum = 500)]
    capacity: i32,
    #[schema(minimum = 1, maximum = 720)]
    ttl_hours: i32,
}

#[derive(Serialize, ToSchema)]
pub struct GroupLink {
    token: Uuid,
    /// UTC Unix seconds, capped at the event cutoff.
    expires_at: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupPreviewRequest {
    #[schema(write_only)]
    token: Uuid,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct GroupPreview {
    label: String,
    date: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupAnswer {
    #[schema(write_only)]
    token: Uuid,
    /// Secret UUIDv4 generated once by the browser for this submission.
    #[schema(write_only)]
    request_id: Uuid,
    #[schema(min_length = 1, max_length = 60)]
    name: String,
    attending: bool,
}

#[derive(Serialize, ToSchema)]
pub struct GroupReceipt {
    response_id: Uuid,
    correction_token: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupCorrection {
    #[schema(write_only)]
    token: Uuid,
    response_id: Uuid,
    #[schema(write_only)]
    correction_token: String,
    #[schema(min_length = 1, max_length = 60)]
    name: String,
    attending: bool,
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct GuestResponse {
    response_id: Uuid,
    /// Unverified self-description. Never interpret as an account or render as markup.
    name: String,
    attending: bool,
    decision: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum GuestDecision {
    Confirmed,
    Dismissed,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupReview {
    decision: GuestDecision,
}

fn invalid() -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_group_request", None)
}
fn closed() -> ApiError {
    ApiError::new(StatusCode::GONE, "group_unavailable", None)
}
fn missing() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", None)
}
fn conflict(reason: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, reason, None)
}
fn database(_: sqlx::Error) -> ApiError {
    ApiError::database()
}

fn clean(value: &str, limit: usize) -> ApiResult<&str> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().count() > limit || value.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(trimmed)
}

async fn owner_tx(state: &AppState, id: i64, owner: &AuthenticatedUser) -> ApiResult<Tx> {
    let mut tx = state.db.begin().await.map_err(database)?;
    sqlx::query("SELECT event_id FROM events WHERE event_id=$1 AND owner_user_id=$2 AND deleted_at IS NULL FOR UPDATE")
        .bind(id)
        .bind(owner.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        .ok_or_else(missing)?;
    Ok(tx)
}

async fn usage(tx: &mut Tx, id: i64) -> ApiResult<(i64, i64)> {
    sqlx::query_as(
        "SELECT count(*), count(*) FILTER(WHERE attending AND decision<>'dismissed')
        FROM event_group_responses WHERE event_id=$1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(database)
}

#[derive(Serialize, ToSchema, sqlx::FromRow)]
pub struct GroupLinkStatus {
    active: bool,
    label: String,
    date: String,
    capacity: i32,
    occupied: i64,
    expires_at: i64,
}

#[utoipa::path(get,path="/events/{event_id}/group-link",tag="events",params(("event_id"=i64,Path)),
responses((status=200,description="Owner settings and current occupancy without the link secret",body=GroupLinkStatus),
(status=401,description="Sign in required"),(status=404,description="Not owner or never configured")))]
pub async fn settings(
    state: web::Data<AppState>,
    id: web::Path<i64>,
    owner: AuthenticatedUser,
) -> ApiResult<HttpResponse> {
    let mut tx = owner_tx(&state, *id, &owner).await?;
    let status = sqlx::query_as::<_, GroupLinkStatus>(
        "SELECT $2 AND EXISTS(SELECT 1 FROM active_group_links WHERE event_id=$1) AS active,
                fiestaaa_decrypt_text(label_ciphertext) AS label,to_char(approved_date,'YYYY-MM-DD') AS date,
                capacity,floor(extract(epoch FROM expires_at))::bigint AS expires_at,
                (SELECT count(*) FROM event_group_responses WHERE event_id=$1 AND attending AND decision<>'dismissed') AS occupied
         FROM event_group_links WHERE event_id=$1")
        .bind(*id)
        .bind(state.group_links_enabled)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        .ok_or_else(missing)?;
    tx.commit().await.map_err(database)?;
    Ok(HttpResponse::Ok().json(status))
}

/// Create or rotate the sole group link. Rotating preserves responses and occupied places.
#[utoipa::path(post,path="/events/{event_id}/group-link",tag="events",request_body=GroupSettings,
params(("event_id"=i64,Path)),responses(
(status=201,description="New secret, display once in a URL fragment only",body=GroupLink),
(status=400,description="Invalid settings",body=ErrorResponse),
(status=401,description="Sign in required",body=ErrorResponse),
(status=404,description="Not owner or disabled",body=ErrorResponse),
(status=409,description="Closed, date mismatch or occupied places exceed requested limit",body=ErrorResponse)))]
pub async fn enable(
    state: web::Data<AppState>,
    id: web::Path<i64>,
    owner: AuthenticatedUser,
    body: web::Json<GroupSettings>,
) -> ApiResult<HttpResponse> {
    if !state.group_links_enabled {
        return Err(missing());
    }
    let label = clean(&body.label, 80)?;
    if !(1..=500).contains(&body.capacity) || !(1..=720).contains(&body.ttl_hours) {
        return Err(invalid());
    }
    let mut tx = owner_tx(&state, *id, &owner).await?;
    if usage(&mut tx, *id).await?.1 > i64::from(body.capacity) {
        return Err(conflict("capacity_below_usage"));
    }
    let token = Uuid::new_v4();
    let expires_at = sqlx::query_scalar(
        "INSERT INTO event_group_links(event_id,token_hash,label_ciphertext,approved_date,capacity,expires_at)
         SELECT event_id,$2,fiestaaa_encrypt_text($3),date_event,$4,LEAST(cutoff,clock_timestamp()+make_interval(hours=>$5))
         FROM group_rsvp_events WHERE event_id=$1 AND to_char(date_event,'YYYY-MM-DD')=$6 AND cutoff>clock_timestamp()
         ON CONFLICT(event_id) DO UPDATE SET token_hash=EXCLUDED.token_hash,label_ciphertext=EXCLUDED.label_ciphertext,
            approved_date=EXCLUDED.approved_date,capacity=EXCLUDED.capacity,expires_at=EXCLUDED.expires_at
         RETURNING floor(extract(epoch FROM expires_at))::bigint")
        .bind(*id)
        .bind(sha256_hex(&token.to_string()))
        .bind(label)
        .bind(body.capacity)
        .bind(body.ttl_hours)
        .bind(&body.date)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        .ok_or_else(|| conflict("event_closed_or_changed"))?;
    tx.commit().await.map_err(database)?;
    Ok(HttpResponse::Created().json(GroupLink { token, expires_at }))
}

#[utoipa::path(delete,path="/events/{event_id}/group-link",tag="events",params(("event_id"=i64,Path)),
responses((status=204,description="Sharing disabled, even if already revoked"),(status=401,description="Sign in required"),(status=404,description="Not owner")))]
pub async fn revoke(
    state: web::Data<AppState>,
    id: web::Path<i64>,
    owner: AuthenticatedUser,
) -> ApiResult<HttpResponse> {
    let mut tx = owner_tx(&state, *id, &owner).await?;
    sqlx::query("UPDATE event_group_links SET token_hash=NULL WHERE event_id=$1")
        .bind(*id)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    tx.commit().await.map_err(database)?;
    Ok(HttpResponse::NoContent().finish())
}

#[utoipa::path(get,path="/events/{event_id}/group-responses",tag="events",params(("event_id"=i64,Path)),
responses((status=200,description="Unverified replies for the organizer only",body=[GuestResponse]),(status=401,description="Sign in required"),(status=404,description="Not owner")))]
pub async fn responses(
    state: web::Data<AppState>,
    id: web::Path<i64>,
    owner: AuthenticatedUser,
) -> ApiResult<HttpResponse> {
    let mut tx = owner_tx(&state, *id, &owner).await?;
    let rows = sqlx::query_as::<_, GuestResponse>(
        "SELECT response_id,fiestaaa_decrypt_text(name_ciphertext) AS name,attending,decision
        FROM event_group_responses WHERE event_id=$1 ORDER BY created_at,response_id",
    )
    .bind(*id)
    .fetch_all(&mut *tx)
    .await
    .map_err(database)?;
    tx.commit().await.map_err(database)?;
    Ok(HttpResponse::Ok().json(rows))
}

#[utoipa::path(post,path="/events/{event_id}/group-responses/{response_id}/review",tag="events",
params(("event_id"=i64,Path),("response_id"=Uuid,Path)),request_body=GroupReview,
responses((status=204,description="Final organizer decision, grants no access"),(status=401,description="Sign in required"),(status=404,description="Not owner"),(status=409,description="Closed, unavailable or already decided")))]
pub async fn review(
    state: web::Data<AppState>,
    path: web::Path<(i64, Uuid)>,
    owner: AuthenticatedUser,
    body: web::Json<GroupReview>,
) -> ApiResult<HttpResponse> {
    let (id, response_id) = path.into_inner();
    let mut tx = owner_tx(&state, id, &owner).await?;
    let decision = match body.decision {
        GuestDecision::Confirmed => "confirmed",
        GuestDecision::Dismissed => "dismissed",
    };
    let result = sqlx::query(
        "UPDATE event_group_responses SET decision=$3
        WHERE event_id=$1 AND response_id=$2 AND decision IN ('pending',$3)
        AND EXISTS(SELECT 1 FROM group_rsvp_events WHERE event_id=$1 AND cutoff>clock_timestamp())",
    )
    .bind(id)
    .bind(response_id)
    .bind(decision)
    .execute(&mut *tx)
    .await
    .map_err(database)?;
    if result.rows_affected() != 1 {
        return Err(conflict("review_unavailable"));
    }
    tx.commit().await.map_err(database)?;
    Ok(HttpResponse::NoContent().finish())
}

async fn authorize(
    req: &HttpRequest,
    state: &AppState,
    token: Uuid,
    scope: &str,
) -> ApiResult<String> {
    if !state.group_links_enabled {
        return Err(closed());
    }
    let remote = invitation_rate_limit_remote(req, state);
    if !state
        .invitation_rate_limiter
        .allow(&format!("group:{scope}:{remote}"))
        .await
    {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            None,
        ));
    }
    Ok(sha256_hex(&token.to_string()))
}

#[utoipa::path(post,path="/group/preview",tag="events",request_body=GroupPreviewRequest,
responses((status=200,description="Read only, organizer-approved fields only",body=GroupPreview),
(status=400,description="Invalid request"),(status=410,description="Link unavailable"),(status=429,description="Rate limited")))]
pub async fn preview(
    state: web::Data<AppState>,
    req: HttpRequest,
    body: web::Json<GroupPreviewRequest>,
) -> ApiResult<HttpResponse> {
    let hash = authorize(&req, &state, body.token, "preview").await?;
    let row = sqlx::query_as::<_, GroupPreview>(
        "SELECT fiestaaa_decrypt_text(label_ciphertext) AS label,
        to_char(approved_date,'YYYY-MM-DD') AS date FROM active_group_links WHERE token_hash=$1",
    )
    .bind(hash)
    .fetch_optional(&state.db)
    .await
    .map_err(database)?
    .ok_or_else(closed)?;
    Ok(HttpResponse::Ok().json(row))
}

// Serialize all writers on the event, including rotations and event deletion.
// Use a second READ COMMITTED statement after waiting, so a preceding commit's
// new occupancy, rotation or revocation is visible before accepting the answer.
async fn guest_tx(state: &AppState, hash: &str) -> ApiResult<(Tx, i64, i32)> {
    let mut tx = state.db.begin().await.map_err(database)?;
    let id: i64 = sqlx::query_scalar(
        "SELECT event_id FROM events WHERE event_id=
        (SELECT event_id FROM event_group_links WHERE token_hash=$1) FOR UPDATE",
    )
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database)?
    .ok_or_else(closed)?;
    let capacity = sqlx::query_scalar(
        "SELECT capacity FROM active_group_links WHERE event_id=$1 AND token_hash=$2",
    )
    .bind(id)
    .bind(hash)
    .fetch_optional(&mut *tx)
    .await
    .map_err(database)?
    .ok_or_else(closed)?;
    Ok((tx, id, capacity))
}

#[utoipa::path(post,path="/group/respond",tag="events",request_body=GroupAnswer,
responses((status=200,description="Existing receipt for retry",body=GroupReceipt),(status=201,description="Independent unverified answer, no membership",body=GroupReceipt),
(status=400,description="Invalid name, request ID or JSON"),(status=409,description="Capacity reached or retry payload changed"),(status=410,description="Link unavailable"),(status=429,description="Rate limited")))]
pub async fn respond(
    state: web::Data<AppState>,
    req: HttpRequest,
    body: web::Json<GroupAnswer>,
) -> ApiResult<HttpResponse> {
    let hash = authorize(&req, &state, body.token, "respond").await?;
    let name = clean(&body.name, 60)?;
    if body.request_id.get_version() != Some(uuid::Version::Random) {
        return Err(invalid());
    }
    let key = sha256_hex(&body.request_id.to_string());
    let (mut tx, id, capacity) = guest_tx(&state, &hash).await?;
    let previous = sqlx::query_as::<_, (Uuid, bool)>(
        "SELECT response_id,fiestaaa_decrypt_text(name_ciphertext)=$4 AND attending=$5 AND NOT corrected AND decision='pending'
         FROM event_group_responses WHERE event_id=$1 AND link_hash=$2 AND request_hash=$3")
        .bind(id)
        .bind(&hash)
        .bind(&key)
        .bind(name)
        .bind(body.attending)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?;
    let response_id = match previous {
        Some((_, false)) => return Err(conflict("response_changed")),
        Some((id, true)) => id,
        None => Uuid::new_v4(),
    };
    // A retry can recover the same receipt without storing the raw capability.
    let correction_token = sha256_hex(&format!(
        "group-correct:v1:{}:{}:{response_id}",
        body.token, body.request_id
    ));
    if previous.is_none() {
        let (total, occupied) = usage(&mut tx, id).await?;
        if total >= 2000 || (body.attending && occupied >= i64::from(capacity)) {
            return Err(conflict("group_full"));
        }
        sqlx::query("INSERT INTO event_group_responses(response_id,event_id,link_hash,request_hash,correction_hash,name_ciphertext,attending)
            VALUES($1,$2,$3,$4,$5,fiestaaa_encrypt_text($6),$7)")
            .bind(response_id)
            .bind(id)
            .bind(hash)
            .bind(key)
            .bind(sha256_hex(&correction_token))
            .bind(name)
            .bind(body.attending)
            .execute(&mut *tx)
            .await
            .map_err(database)?;
    }
    tx.commit().await.map_err(database)?;
    let mut reply = if previous.is_none() {
        HttpResponse::Created()
    } else {
        HttpResponse::Ok()
    };
    Ok(reply.json(GroupReceipt {
        response_id,
        correction_token,
    }))
}

#[utoipa::path(post,path="/group/correct",tag="events",request_body=GroupCorrection,
responses((status=204,description="One correction per pending reply, identical retry accepted"),
(status=400,description="Invalid input"),(status=409,description="Capacity reached or correction spent"),(status=410,description="Link or receipt unavailable"),(status=429,description="Rate limited")))]
pub async fn correct(
    state: web::Data<AppState>,
    req: HttpRequest,
    body: web::Json<GroupCorrection>,
) -> ApiResult<HttpResponse> {
    let hash = authorize(&req, &state, body.token, "correct").await?;
    let name = clean(&body.name, 60)?;
    let (mut tx, id, capacity) = guest_tx(&state, &hash).await?;
    let (old_answer, corrected, same_name) = sqlx::query_as::<_, (bool, bool, bool)>(
        "SELECT attending,corrected,fiestaaa_decrypt_text(name_ciphertext)=$5 FROM event_group_responses
         WHERE event_id=$1 AND link_hash=$2 AND response_id=$3 AND correction_hash=$4 AND decision='pending'")
        .bind(id)
        .bind(hash)
        .bind(body.response_id)
        .bind(sha256_hex(&body.correction_token))
        .bind(name)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        .ok_or_else(closed)?;
    if corrected {
        if old_answer == body.attending && same_name {
            return Ok(HttpResponse::NoContent().finish());
        }
        return Err(conflict("correction_used"));
    }
    if !old_answer && body.attending && usage(&mut tx, id).await?.1 >= i64::from(capacity) {
        return Err(conflict("group_full"));
    }
    sqlx::query("UPDATE event_group_responses SET name_ciphertext=fiestaaa_encrypt_text($2),attending=$3,corrected=TRUE
        WHERE response_id=$1")
        .bind(body.response_id)
        .bind(name)
        .bind(body.attending)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    tx.commit().await.map_err(database)?;
    Ok(HttpResponse::NoContent().finish())
}
