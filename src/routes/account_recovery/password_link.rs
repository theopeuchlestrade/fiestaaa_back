use crate::{
    api_error::{ApiError, ApiResult},
    auth::{
        AuthenticatedUser, build_cleared_session_cookie, hash_password, recent_provider_session,
        should_secure_cookie, validate_password_strength,
    },
    models::{ErrorResponse, StatusResponse},
    routes::auth::enforce_auth_rate_limit,
    state::AppState,
};
use actix_web::{HttpRequest, HttpResponse, get, http::StatusCode, post, web};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct LoginMethods {
    password_enabled: bool,
    can_add_password: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordLinkRequest {
    /// Expected signed-in account (guards against cookie changes in another tab).
    public_id: Uuid,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PasswordLinkConfirm {
    public_id: Uuid,
    #[schema(pattern = "^[0-9]{8}$", write_only)]
    code: String,
    #[schema(write_only)]
    password: String,
}

fn unavailable() -> ApiError {
    ApiError::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "recovery_unavailable",
        None,
    )
}
fn conflict() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "method_unavailable", None)
}
fn limited() -> ApiError {
    ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", None)
}
fn invalid() -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_or_expired_proof", None)
}

fn mail_config(state: &AppState) -> Option<(&str, &str, &str)> {
    Some((
        state.password_link_mail_url.as_deref()?,
        state.invitation_email_sender.as_deref()?,
        state.invitation_email_api_key.as_deref()?,
    ))
}

async fn methods(state: &AppState, user: &AuthenticatedUser) -> ApiResult<LoginMethods> {
    let (enabled, provider) = sqlx::query_as::<_, (bool, bool)>(
        "SELECT password_login_enabled, EXISTS(SELECT 1 FROM oauth_identities WHERE user_id = users.id)
         FROM users WHERE id=$1 AND NOT suspended AND session_version=$2")
        .bind(user.id)
        .bind(user.session_version)
        .fetch_optional(&state.db)
        .await.map_err(|_| unavailable())?.ok_or_else(conflict)?;
    Ok(LoginMethods {
        password_enabled: enabled,
        can_add_password: !enabled && provider && mail_config(state).is_some(),
    })
}

#[utoipa::path(get,path="/me/login-methods",tag="auth",responses(
    (status=200,description="Login methods of the authenticated account",body=LoginMethods),
    (status=401,description="Invalid session",body=ErrorResponse),
    (status=503,description="Unavailable",body=ErrorResponse)))]
#[get("/me/login-methods")]
pub async fn login_methods(
    state: web::Data<AppState>,
    user: AuthenticatedUser,
) -> ApiResult<HttpResponse> {
    let result = methods(&state, &user).await?;
    Ok(HttpResponse::Ok()
        .insert_header(("Cache-Control", "no-store"))
        .json(result))
}

async fn authorize(
    req: &HttpRequest,
    state: &AppState,
    user: &AuthenticatedUser,
    expected: Uuid,
    scope: &str,
) -> ApiResult<String> {
    if enforce_auth_rate_limit(req, state, scope).await.is_err()
        || !state
            .auth_rate_limiter
            .allow(&format!("{scope}:account:{}", user.id))
            .await
    {
        return Err(limited());
    }
    let session = recent_provider_session(req, &state.jwt_secret)
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "recent_login_required", None))?;
    mail_config(state).ok_or_else(unavailable)?;
    if expected != user.public_id || !methods(state, user).await?.can_add_password {
        return Err(conflict());
    }
    Ok(session)
}

// A database dump alone must not permit offline guesses of the short code.
fn proof(state: &AppState, session: &str, code: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(state.jwt_secret.as_bytes()).expect("HMAC key");
    mac.update(b"fiestaaa/password-link/v1:");
    mac.update(session.as_bytes());
    mac.update(code.as_bytes());
    mac
}

/// Send an eight-digit code to the account email. Requires direct provider login within 15 minutes.
#[utoipa::path(post,path="/me/password-link/request",tag="auth",request_body=PasswordLinkRequest,responses(
(status=202,description="verification_requested, code valid for ten minutes in this session",body=StatusResponse),
(status=401,description="Invalid session",body=ErrorResponse),
(status=403,description="recent_login_required",body=ErrorResponse),
(status=409,description="method_unavailable",body=ErrorResponse),
(status=429,description="rate_limited",body=ErrorResponse),
(status=503,description="recovery_unavailable",body=ErrorResponse)))]
#[post("/me/password-link/request")]
pub async fn request_link(
    req: HttpRequest,
    state: web::Data<AppState>,
    user: AuthenticatedUser,
    payload: web::Json<PasswordLinkRequest>,
) -> ApiResult<HttpResponse> {
    let session = authorize(
        &req,
        &state,
        &user,
        payload.public_id,
        "password-link-request",
    )
    .await?;
    let (url, sender, key) = mail_config(&state).ok_or_else(unavailable)?;
    let code = format!("{:08}", rand::random_range(0..100_000_000u32));
    let digest = proof(&state, &session, &code).finalize().into_bytes();
    let result = sqlx::query(
        "INSERT INTO password_link_challenges(user_id,session_hash,email_lookup_hash,proof_mac,expires_at)
         SELECT id,$2,email_lookup_hash,$3,NOW()+INTERVAL '10 minutes' FROM users
         WHERE id=$1 AND NOT suspended AND NOT password_login_enabled AND session_version=$4
         AND fiestaaa_email_matches(email_lookup_hash,$5)
         ON CONFLICT(user_id) DO UPDATE SET session_hash=EXCLUDED.session_hash,email_lookup_hash=EXCLUDED.email_lookup_hash,
         proof_mac=EXCLUDED.proof_mac,expires_at=EXCLUDED.expires_at,requested_at=NOW(),attempts=0
         WHERE password_link_challenges.requested_at <= NOW()-INTERVAL '60 seconds'")
        .bind(user.id)
        .bind(&session)
        .bind(digest.as_slice())
        .bind(user.session_version)
        .bind(&user.email)
        .execute(&state.db)
        .await.map_err(|_| unavailable())?;
    if result.rows_affected() != 1 {
        return Err(limited());
    }
    let sent = state.http_client
        .post(url)
        .bearer_auth(key)
        .json(&json!({"from":sender,"to":[user.email],"subject":"Fiestaaa — Ajouter un mot de passe / Add a password",
            "text":format!("Code Fiestaaa : {code}\n\nValable 10 minutes pour ajouter un mot de passe. Ne le partagez pas. Ignorez ce message si vous n’avez rien demandé.\nValid for 10 minutes to add a password. Do not share it. Ignore this message if you did not request it.")}))
        .send().await;
    if !sent.is_ok_and(|r| r.status().is_success()) {
        crate::observability::record_email_error("password_link_delivery_failed");
        // Preserve the cooldown, but invalidate a code with uncertain delivery.
        sqlx::query("UPDATE password_link_challenges SET expires_at=NOW() WHERE user_id=$1 AND proof_mac=$2")
            .bind(user.id)
            .bind(digest.as_slice())
            .execute(&state.db)
            .await.map_err(|_| unavailable())?;
        return Err(unavailable());
    }
    Ok(HttpResponse::Accepted()
        .insert_header(("Cache-Control", "no-store"))
        .json(json!({"status":"verification_requested"})))
}

/// Verify in the same recent provider session. Success revokes all sessions and requires a fresh login.
#[utoipa::path(post,path="/me/password-link/confirm",tag="auth",request_body=PasswordLinkConfirm,responses(
(status=200,description="password_linked",body=StatusResponse),
(status=400,description="weak_password or invalid_or_expired_proof",body=ErrorResponse),
(status=401,description="Invalid session",body=ErrorResponse),
(status=403,description="recent_login_required",body=ErrorResponse),
(status=409,description="method_unavailable",body=ErrorResponse),
(status=429,description="rate_limited",body=ErrorResponse),
(status=503,description="recovery_unavailable",body=ErrorResponse)))]
#[post("/me/password-link/confirm")]
pub async fn confirm_link(
    req: HttpRequest,
    state: web::Data<AppState>,
    user: AuthenticatedUser,
    payload: web::Json<PasswordLinkConfirm>,
) -> ApiResult<HttpResponse> {
    let session = authorize(
        &req,
        &state,
        &user,
        payload.public_id,
        "password-link-confirm",
    )
    .await?;
    let input = payload.into_inner();
    if input.password.len() > 1024 || validate_password_strength(&input.password).is_err() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "weak_password",
            None,
        ));
    }
    if input.code.len() != 8 || !input.code.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid());
    }
    // Charge each guess atomically, even on failure. Never hold a row lock while hashing.
    let digest = sqlx::query_scalar::<_, Vec<u8>>(
        "UPDATE password_link_challenges SET attempts=attempts+1
         WHERE user_id=$1 AND session_hash=$2 AND expires_at>NOW() AND attempts<5 RETURNING proof_mac")
        .bind(user.id)
        .bind(&session)
        .fetch_optional(&state.db)
        .await.map_err(|_| unavailable())?.ok_or_else(invalid)?;
    proof(&state, &session, &input.code)
        .verify_slice(&digest)
        .map_err(|_| invalid())?;
    let hash = web::block(move || hash_password(&input.password))
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    let mut tx = state.db.begin().await.map_err(|_| unavailable())?;
    let changed = sqlx::query(
        "WITH consumed AS (
            DELETE FROM password_link_challenges WHERE user_id=$1 AND session_hash=$2 AND proof_mac=$3
            AND expires_at>NOW() RETURNING email_lookup_hash
         )
         UPDATE users SET password_hash=$4,password_login_enabled=TRUE,session_version=session_version+1
         WHERE id=$1 AND session_version=$5 AND NOT suspended AND NOT password_login_enabled
         AND email_lookup_hash IN (SELECT email_lookup_hash FROM consumed)
         AND EXISTS (SELECT 1 FROM oauth_identities WHERE user_id=$1)
         AND NOT EXISTS (SELECT 1 FROM revoked_auth_tokens WHERE token_hash=$2)")
        .bind(user.id)
        .bind(&session)
        .bind(digest)
        .bind(hash)
        .bind(user.session_version)
        .execute(&mut *tx)
        .await.map_err(|_| unavailable())?;
    if changed.rows_affected() != 1 {
        return Err(invalid());
    }
    sqlx::query("DELETE FROM password_resets WHERE user_id=$1")
        .bind(user.id)
        .execute(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
    tx.commit().await.map_err(|_| unavailable())?;
    Ok(HttpResponse::Ok()
        .insert_header(("Cache-Control", "no-store"))
        .append_header((
            "Set-Cookie",
            build_cleared_session_cookie(should_secure_cookie(
                &req,
                &state.app_base_url,
                state.trust_proxy_headers,
            ))
            .to_string(),
        ))
        .json(json!({"status":"password_linked"})))
}
