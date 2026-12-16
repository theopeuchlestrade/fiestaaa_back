use actix_web::http::header::{CACHE_CONTROL, CONTENT_TYPE, PRAGMA, SET_COOKIE};
use actix_web::{HttpRequest, HttpResponse, Responder, post, web};
use log::{error, warn};
use serde::Deserialize;
use serde_json::json;
use sqlx::{Error, PgPool, Row};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    auth::{
        build_cleared_session_cookie, build_session_cookie, encode_jwt, fetch_user_auth,
        hash_password, now_ts, random_password_token, revoke_auth_token_from_request,
        should_secure_cookie, validate_password_strength, verify_password,
        verify_password_for_missing_user,
    },
    handles::{generate_unique_handle, handle_available, is_valid_handle, normalize_handle},
    models::{
        AppleClaims, Claims, CompleteRegistrationPayload, ErrorResponse, LoginPayload,
        OAuthPayload, RegisterPayload, StatusResponse, TokenResponse, VerifyEmailPayload,
    },
    observability,
    security::{normalize_email, sha256_hex},
    state::AppState,
};

const EMAIL_VERIFICATION_TTL_HOURS: i64 = 24;
const AUTH_RESPONSE_HEADER: &str = "X-Fiestaaa-Auth-Response";

#[derive(Debug, Clone, sqlx::FromRow)]
struct PendingRegistrationRow {
    email: String,
    verification_expires_at: OffsetDateTime,
}

#[derive(Deserialize)]
pub struct OAuthPath {
    provider: String,
}

fn auth_rate_limit_remote(req: &HttpRequest, state: &AppState) -> String {
    if state.trust_proxy_headers {
        return req
            .connection_info()
            .realip_remote_addr()
            .unwrap_or("unknown")
            .to_string();
    }

    req.peer_addr()
        .map(|addr| addr.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

pub(crate) async fn enforce_auth_rate_limit(
    req: &HttpRequest,
    state: &AppState,
    scope: &str,
) -> Result<(), HttpResponse> {
    let remote = auth_rate_limit_remote(req, state);
    let key = format!("auth:{scope}:{remote}");
    if state.auth_rate_limiter.allow(&key).await {
        Ok(())
    } else {
        observability::record_auth_error("rate_limited");
        Err(HttpResponse::TooManyRequests().json(ErrorResponse {
            error: "rate_limited".into(),
            details: Some("too many authentication attempts".into()),
        }))
    }
}

fn token_response(
    token: String,
    public_id: String,
    email: String,
    handle: String,
    secure_cookie: bool,
    include_body_token: bool,
    refresh_token: Option<String>,
) -> HttpResponse {
    HttpResponse::Ok()
        .insert_header((CONTENT_TYPE, "application/json"))
        .insert_header((CACHE_CONTROL, "no-store"))
        .insert_header((PRAGMA, "no-cache"))
        .append_header((
            SET_COOKIE,
            build_session_cookie(&token, secure_cookie).to_string(),
        ))
        .json(TokenResponse {
            refresh_token,
            token: if include_body_token {
                token
            } else {
                String::new()
            },
            public_id,
            email,
            handle,
        })
}

fn auth_response_includes_body_token(req: &HttpRequest) -> bool {
    req.headers()
        .get(AUTH_RESPONSE_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.eq_ignore_ascii_case("bearer") || value.eq_ignore_ascii_case("bearer-refresh")
        })
}

// The opt-in keeps older native releases and cookie-only web clients compatible.
fn wants_refresh_session(req: &HttpRequest) -> bool {
    req.headers()
        .get(AUTH_RESPONSE_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("bearer-refresh"))
}

fn session_db_error() -> HttpResponse {
    HttpResponse::InternalServerError().json(ErrorResponse {
        error: "db_error".into(),
        details: None,
    })
}

fn refresh_secret() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

async fn issue_session(
    req: &HttpRequest,
    state: &AppState,
    mut claims: Claims,
    email: String,
    handle: String,
) -> HttpResponse {
    let refresh_token = if wants_refresh_session(req) {
        claims.exp = (now_ts() + 3600) as usize;
        let token = refresh_secret();
        let result = sqlx::query(
            "INSERT INTO mobile_sessions (id, user_id, session_version, token_hash, token_ciphertext)
             SELECT $1, id, $2, $3, fiestaaa_encrypt_text($4) FROM users WHERE public_id = $5")
            .bind(Uuid::new_v4()).bind(claims.session_version).bind(sha256_hex(&token))
            .bind(&token).bind(Uuid::parse_str(&claims.sub).expect("issued public ID"))
            .execute(&state.db).await;
        if !matches!(result, Ok(r) if r.rows_affected() == 1) {
            return session_db_error();
        }
        Some(token)
    } else {
        None
    };
    session_response(req, state, &claims, email, handle, refresh_token)
}

fn session_response(
    req: &HttpRequest,
    state: &AppState,
    claims: &Claims,
    email: String,
    handle: String,
    refresh_token: Option<String>,
) -> HttpResponse {
    let token = if refresh_token.is_some() {
        crate::auth::encode_mobile_jwt(claims, &state.jwt_secret)
    } else {
        encode_jwt(claims, &state.jwt_secret)
    };
    match token {
        Ok(token) => token_response(
            token,
            claims.sub.clone(),
            email,
            handle,
            should_secure_cookie(req, &state.app_base_url, state.trust_proxy_headers),
            auth_response_includes_body_token(req),
            refresh_token,
        ),
        Err(_) => HttpResponse::InternalServerError().json(ErrorResponse {
            error: "token_creation_failed".into(),
            details: None,
        }),
    }
}

#[derive(sqlx::FromRow)]
struct MobileSession {
    id: Uuid,
    token_hash: String,
    token: String,
    previous_valid: bool,
    valid: bool,
    public_id: Uuid,
    session_version: i64,
    email: String,
    handle: String,
}

#[utoipa::path(
    post, path = "/auth/refresh", tag = "auth",
    request_body = crate::models::RefreshSessionPayload,
    params(("X-Fiestaaa-Auth-Response" = String, Header, description = "Must be bearer-refresh; native clients only. With no refresh_token, a valid legacy Bearer session is upgraded.")),
    responses(
        (status = 200, description = "Renewed native session", body = TokenResponse),
        (status = 401, description = "Expired or revoked session", body = ErrorResponse),
        (status = 500, description = "Temporary server failure", body = ErrorResponse)
    )
)]
#[post("/auth/refresh")]
pub async fn refresh_session(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: web::Json<crate::models::RefreshSessionPayload>,
) -> HttpResponse {
    // Requiring a custom native header also prevents ambient-cookie CSRF.
    if !wants_refresh_session(&req) {
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "native_session_required".into(),
            details: None,
        });
    }
    let Some(token) = payload.refresh_token.as_deref() else {
        if !crate::auth::is_legacy_bearer(&req, &state.jwt_secret) {
            return invalid_refresh();
        }
        return match crate::auth::extract_authenticated_user(&req, &state.db, &state.jwt_secret)
            .await
        {
            Ok(user) => {
                issue_session(
                    &req,
                    &state,
                    Claims {
                        sub: user.public_id.to_string(),
                        session_version: user.session_version,
                        handle: user.handle.clone(),
                        exp: user.exp,
                    },
                    user.email,
                    user.handle,
                )
                .await
            }
            Err(response) => response,
        };
    };
    let hash = sha256_hex(token);
    let mut tx = match state.db.begin().await {
        Ok(tx) => tx,
        Err(_) => return session_db_error(),
    };
    let row = sqlx::query_as::<_, MobileSession>(
        "SELECT s.id, s.token_hash, fiestaaa_decrypt_text(s.token_ciphertext) AS token,
                COALESCE(s.previous_valid_until > NOW(), FALSE) AS previous_valid,
                (s.expires_at > NOW() AND s.created_at + INTERVAL '365 days' > NOW()
                 AND s.session_version = u.session_version AND NOT u.suspended) AS valid,
                u.public_id, u.session_version, fiestaaa_decrypt_text(u.email_ciphertext) AS email, u.handle
         FROM mobile_sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1 OR s.previous_token_hash = $1 FOR UPDATE OF s")
        .bind(&hash).fetch_optional(&mut *tx).await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return invalid_refresh(),
        Err(_) => return session_db_error(),
    };
    if !row.valid || (hash != row.token_hash && !row.previous_valid) {
        return invalid_refresh();
    }
    // Retry of a lost response returns the same secret for five minutes. The
    // row lock serializes concurrent renewals across requests/devices.
    let next = if hash == row.token_hash {
        let next = refresh_secret();
        if sqlx::query(
            "UPDATE mobile_sessions SET previous_token_hash = token_hash,
             previous_valid_until = NOW() + INTERVAL '5 minutes', token_hash = $2,
             token_ciphertext = fiestaaa_encrypt_text($3),
             expires_at = LEAST(NOW() + INTERVAL '90 days', created_at + INTERVAL '365 days')
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(sha256_hex(&next))
        .bind(&next)
        .execute(&mut *tx)
        .await
        .is_err()
        {
            return session_db_error();
        }
        next
    } else {
        row.token
    };
    if tx.commit().await.is_err() {
        return session_db_error();
    }
    let claims = Claims {
        sub: row.public_id.to_string(),
        session_version: row.session_version,
        handle: row.handle.clone(),
        exp: (now_ts() + 3600) as usize,
    };
    session_response(&req, &state, &claims, row.email, row.handle, Some(next))
}

fn invalid_refresh() -> HttpResponse {
    HttpResponse::Unauthorized().json(ErrorResponse {
        error: "invalid_refresh_token".into(),
        details: None,
    })
}

async fn cleanup_expired_pending_registrations(db: &PgPool) -> Result<(), HttpResponse> {
    sqlx::query("DELETE FROM pending_registrations WHERE verification_expires_at < NOW()")
        .execute(db)
        .await
        .map_err(|_| {
            HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            })
        })?;
    Ok(())
}

async fn pending_handle_exists(db: &PgPool, handle: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
            SELECT 1
            FROM pending_registrations
            WHERE lower(handle) = lower($1)
        )",
    )
    .bind(handle)
    .fetch_one(db)
    .await
}

async fn registration_handle_available(db: &PgPool, handle: &str) -> Result<bool, sqlx::Error> {
    Ok(handle_available(db, handle).await? && !pending_handle_exists(db, handle).await?)
}

async fn generate_registration_handle(state: &AppState) -> Result<String, HttpResponse> {
    for _ in 0..32 {
        let handle = match generate_unique_handle(&state.db).await {
            Ok(value) => value,
            Err(_) => {
                return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "handle_generation_failed".into(),
                    details: None,
                }));
            }
        };

        match registration_handle_available(&state.db, &handle).await {
            Ok(true) => return Ok(handle),
            Ok(false) => continue,
            Err(_) => {
                return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "db_error".into(),
                    details: None,
                }));
            }
        }
    }

    Err(HttpResponse::InternalServerError().json(ErrorResponse {
        error: "handle_generation_failed".into(),
        details: None,
    }))
}

fn pending_placeholder_hash() -> Result<String, HttpResponse> {
    hash_password(&random_password_token()).map_err(|_| {
        HttpResponse::InternalServerError().json(ErrorResponse {
            error: "hash_failed".into(),
            details: None,
        })
    })
}

async fn resolve_final_handle(
    state: &AppState,
    requested_handle: Option<&str>,
) -> Result<String, HttpResponse> {
    if let Some(raw_handle) = requested_handle {
        let normalized = normalize_handle(raw_handle).normalized;
        if !is_valid_handle(&normalized) {
            return Err(HttpResponse::BadRequest().json(ErrorResponse {
                error: "invalid_handle".into(),
                details: Some("format attendu: 4-32 chars [a-z0-9._-]".into()),
            }));
        }
        return match handle_available(&state.db, &normalized).await {
            Ok(true) => Ok(normalized),
            Ok(false) => Err(HttpResponse::Conflict().json(ErrorResponse {
                error: "handle_taken".into(),
                details: None,
            })),
            Err(_) => Err(HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            })),
        };
    }

    generate_unique_handle(&state.db).await.map_err(|_| {
        HttpResponse::InternalServerError().json(ErrorResponse {
            error: "handle_generation_failed".into(),
            details: None,
        })
    })
}

fn build_email_verification_link(base_url: &str, token: &str) -> String {
    let canonical = if base_url.trim_end_matches('/') == "https://fiestaaa.app" {
        "https://fiestaaa.app/link"
    } else {
        base_url
    };
    let trimmed = canonical.trim_end_matches('/');
    if trimmed.contains('?') {
        format!("{trimmed}&verifyEmailToken={token}")
    } else {
        format!("{trimmed}?verifyEmailToken={token}")
    }
}

fn is_valid_registration_email(email: &str) -> bool {
    if email.len() > 254
        || email.chars().any(char::is_whitespace)
        || !email.is_ascii()
        || email.matches('@').count() != 1
    {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local.len() <= 64
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && domain
            .split('.')
            .all(|label| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-'))
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn send_verification_email(
    state: &AppState,
    email: &str,
    verification_link: &str,
) -> Result<bool, HttpResponse> {
    let Some(sender) = state.invitation_email_sender.as_ref() else {
        warn!("Registration kept pending because INVITATION_EMAIL_SENDER is missing");
        observability::record_email_error("verification_sender_missing");
        return Ok(false);
    };
    let Some(api_key) = state.invitation_email_api_key.as_ref() else {
        warn!("Registration kept pending because RESEND_API_KEY is missing");
        observability::record_email_error("verification_api_key_missing");
        return Ok(false);
    };

    let subject = "Verify your Fiestaaa email address";
    let text = format!(
        "Welcome to Fiestaaa.\n\nVerify your email address by opening this link:\n{verification_link}\n\nThis link expires in {EMAIL_VERIFICATION_TTL_HOURS} hours."
    );
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <title>Verify your Fiestaaa email</title>
</head>
<body style="margin:0;padding:24px;background:#f8fafc;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;color:#0f172a;">
  <div style="max-width:560px;margin:0 auto;background:#ffffff;border-radius:16px;padding:28px;border:1px solid #e2e8f0;">
    <h1 style="margin:0 0 12px;font-size:24px;">Verify your email address</h1>
    <p style="margin:0 0 16px;color:#475569;">Finish creating your Fiestaaa account by confirming that you control this email address.</p>
    <p style="margin:0 0 20px;">
      <a href="{verification_link_html}" style="display:inline-block;padding:14px 20px;background:#0f172a;color:#ffffff;text-decoration:none;border-radius:10px;font-weight:700;">Verify email</a>
    </p>
    <p style="margin:0;color:#64748b;font-size:13px;">If the button does not work, copy and paste this link into your browser:</p>
    <p style="margin:8px 0 0;font-size:13px;word-break:break-all;"><a href="{verification_link_html}" style="color:#0f172a;">{verification_link_html}</a></p>
    <p style="margin:20px 0 0;color:#64748b;font-size:13px;">This link expires in {ttl_hours} hours.</p>
  </div>
</body>
</html>"#,
        verification_link_html = escape_html(verification_link),
        ttl_hours = EMAIL_VERIFICATION_TTL_HOURS,
    );

    let payload = json!({
        "from": sender,
        "to": [email],
        "subject": subject,
        "text": text,
        "html": html
    });

    let response = state
        .http_client
        .post("https://api.resend.com/emails")
        .bearer_auth(api_key)
        .json(&payload)
        .send()
        .await;

    match response {
        Ok(resp) if resp.status().is_success() => Ok(true),
        Ok(resp) => {
            let status = resp.status();
            warn!("verification email provider failure: status {status}");
            observability::record_email_error("verification_provider_failure");
            Err(HttpResponse::BadGateway().json(ErrorResponse {
                error: "email_send_failed".into(),
                details: Some(format!("provider status {status}")),
            }))
        }
        Err(err) => {
            error!("verification email transport failure: {err}");
            observability::record_email_error("verification_transport_failure");
            observability::capture_message(
                sentry::Level::Error,
                &format!("verification email transport failure: {err}"),
            );
            Err(HttpResponse::BadGateway().json(ErrorResponse {
                error: "email_send_failed".into(),
                details: Some("transport_error".into()),
            }))
        }
    }
}

#[utoipa::path(
    post,
    path = "/auth/register",
    tag = "auth",
    request_body = RegisterPayload,
    responses(
        (status = 201, description = "Registration pending email verification", body = StatusResponse),
        (status = 400, description = "Invalid payload", body = ErrorResponse),
        (status = 429, description = "Too many attempts", body = ErrorResponse),
        (status = 500, description = "Database or hashing error", body = ErrorResponse)
    )
)]
#[post("/auth/register")]
pub async fn register(
    req: HttpRequest,
    state: web::Data<AppState>,
    payload: web::Json<RegisterPayload>,
) -> impl Responder {
    if let Err(resp) = enforce_auth_rate_limit(&req, state.get_ref(), "register").await {
        return resp;
    }

    let email = normalize_email(&payload.email);

    if !is_valid_registration_email(&email) {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_payload".into(),
            details: None,
        });
    }
    let email_rate_limit_key = format!("auth:register-email:{}", sha256_hex(&email));
    if !state.auth_rate_limiter.allow(&email_rate_limit_key).await {
        observability::record_auth_error("rate_limited");
        return HttpResponse::TooManyRequests().json(ErrorResponse {
            error: "rate_limited".into(),
            details: None,
        });
    }
    if let Err(resp) = cleanup_expired_pending_registrations(&state.db).await {
        return resp;
    }
    match fetch_user_by_email(&state.db, &email).await {
        Ok(Some(_)) => {
            return HttpResponse::Created().json(StatusResponse {
                status: "verification_pending".into(),
            });
        }
        Ok(None) => {}
        Err(_) => {
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    }

    let verification_token = Uuid::new_v4().to_string();
    let verification_token_hash = sha256_hex(&verification_token);
    let verification_expires_at =
        OffsetDateTime::now_utc() + Duration::hours(EMAIL_VERIFICATION_TTL_HOURS);

    let mut tx = match state.db.begin().await {
        Ok(value) => value,
        Err(_) => {
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    let pending_token = match sqlx::query_scalar::<_, String>(
        "UPDATE pending_registrations
         SET verification_token_hash = CASE
                 WHEN verification_token_ciphertext IS NULL THEN $2
                 ELSE verification_token_hash
             END,
             verification_token_ciphertext = CASE
                 WHEN verification_token_ciphertext IS NULL THEN fiestaaa_encrypt_text($4)
                 ELSE verification_token_ciphertext
             END,
             verification_expires_at = CASE
                 WHEN verification_token_ciphertext IS NULL THEN $3
                 ELSE verification_expires_at
             END,
             updated_at = NOW()
         WHERE fiestaaa_email_matches(email_lookup_hash, $1)
         RETURNING fiestaaa_decrypt_text(verification_token_ciphertext)",
    )
    .bind(&email)
    .bind(&verification_token_hash)
    .bind(verification_expires_at)
    .bind(&verification_token)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(value) => value,
        Err(_) => {
            let _ = tx.rollback().await;
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    if let Some(pending_token) = pending_token {
        if tx.commit().await.is_err() {
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
        let verification_link = build_email_verification_link(&state.app_base_url, &pending_token);
        return match send_verification_email(state.get_ref(), &email, &verification_link).await {
            Ok(email_sent) => HttpResponse::Created().json(StatusResponse {
                status: if email_sent {
                    "verification_email_sent".into()
                } else {
                    "verification_pending".into()
                },
            }),
            Err(resp) => resp,
        };
    }

    let handle = match generate_registration_handle(state.get_ref()).await {
        Ok(handle) => handle,
        Err(resp) => {
            let _ = tx.rollback().await;
            return resp;
        }
    };
    let hash = match pending_placeholder_hash() {
        Ok(hash) => hash,
        Err(resp) => {
            let _ = tx.rollback().await;
            return resp;
        }
    };

    let res = sqlx::query(
        "INSERT INTO pending_registrations (
            email_ciphertext,
            email_lookup_hash,
            password_hash,
            handle,
            verification_token_hash,
            verification_token_ciphertext,
            verification_expires_at
         ) VALUES (
            fiestaaa_encrypt_text($1),
            fiestaaa_email_lookup($1),
            $2,
            $3,
            $4,
            fiestaaa_encrypt_text($5),
            $6
         )",
    )
    .bind(&email)
    .bind(&hash)
    .bind(&handle)
    .bind(&verification_token_hash)
    .bind(&verification_token)
    .bind(verification_expires_at)
    .execute(&mut *tx)
    .await;

    match res {
        Ok(_) => {
            if tx.commit().await.is_err() {
                return HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "db_error".into(),
                    details: None,
                });
            }

            let verification_link =
                build_email_verification_link(&state.app_base_url, &verification_token);
            match send_verification_email(state.get_ref(), &email, &verification_link).await {
                Ok(email_sent) => HttpResponse::Created().json(StatusResponse {
                    status: if email_sent {
                        "verification_email_sent".into()
                    } else {
                        "verification_pending".into()
                    },
                }),
                Err(resp) => resp,
            }
        }
        Err(e) => {
            let _ = tx.rollback().await;
            match e {
                Error::Database(db_err) if db_err.code().as_deref() == Some("23505") => {
                    let constraint = db_err.constraint().unwrap_or_default();
                    let error = if constraint.contains("handle") {
                        "handle_taken"
                    } else {
                        "email_taken"
                    };
                    HttpResponse::Conflict().json(ErrorResponse {
                        error: error.into(),
                        details: None,
                    })
                }
                _ => HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "db_error".into(),
                    details: None,
                }),
            }
        }
    }
}

#[utoipa::path(
    post,
    path = "/auth/verify-email",
    tag = "auth",
    request_body = VerifyEmailPayload,
    responses(
        (status = 200, description = "Email verified and registration can be completed", body = StatusResponse),
        (status = 400, description = "Invalid token", body = ErrorResponse),
        (status = 410, description = "Expired token", body = ErrorResponse),
        (status = 500, description = "Database error", body = ErrorResponse)
    )
)]
#[post("/auth/verify-email")]
pub async fn verify_email(
    state: web::Data<AppState>,
    payload: web::Json<VerifyEmailPayload>,
) -> impl Responder {
    let token = payload.token.trim();
    if token.is_empty() {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("token requis".into()),
        });
    }

    let verification_token = match Uuid::parse_str(token) {
        Ok(value) => value,
        Err(_) => {
            return HttpResponse::BadRequest().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("format de token invalide".into()),
            });
        }
    };
    let verification_token_hash = sha256_hex(&verification_token.to_string());

    let mut tx = match state.db.begin().await {
        Ok(value) => value,
        Err(_) => {
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    let pending = match sqlx::query_as::<_, PendingRegistrationRow>(
        "SELECT fiestaaa_decrypt_text(email_ciphertext) AS email, verification_expires_at
         FROM pending_registrations
         WHERE verification_token_hash = $1
         FOR UPDATE",
    )
    .bind(&verification_token_hash)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => {
            let _ = tx.rollback().await;
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    let Some(pending) = pending else {
        let _ = tx.rollback().await;
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("token inconnu".into()),
        });
    };

    if pending.verification_expires_at < OffsetDateTime::now_utc() {
        let _ = sqlx::query(
            "DELETE FROM pending_registrations WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
        )
        .bind(&pending.email)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
        return HttpResponse::Gone().json(ErrorResponse {
            error: "expired_token".into(),
            details: Some("ce lien de verification a expire".into()),
        });
    }

    match fetch_user_by_email(&state.db, &pending.email).await {
        Ok(Some(_)) => {
            let _ = sqlx::query(
                "DELETE FROM pending_registrations WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
            )
                .bind(&pending.email)
                .execute(&mut *tx)
                .await;
            if tx.commit().await.is_err() {
                return HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "db_error".into(),
                    details: None,
                });
            }
            return HttpResponse::Ok().json(StatusResponse {
                status: "already_verified".into(),
            });
        }
        Ok(None) => {}
        Err(_) => {
            let _ = tx.rollback().await;
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    }

    if tx.rollback().await.is_err() {
        return HttpResponse::InternalServerError().json(ErrorResponse {
            error: "db_error".into(),
            details: None,
        });
    }

    HttpResponse::Ok().json(StatusResponse {
        status: "setup_required".into(),
    })
}

#[utoipa::path(
    post,
    path = "/auth/complete-registration",
    tag = "auth",
    params(
        ("X-Fiestaaa-Auth-Response" = Option<String>, Header, description = "Set to `bearer-refresh` for a renewable native session, or `bearer` for legacy access only. Omit for cookie-only web sessions.")
    ),
    request_body = CompleteRegistrationPayload,
    responses(
        (status = 200, description = "Registration completed", body = TokenResponse),
        (status = 400, description = "Invalid payload or token", body = ErrorResponse),
        (status = 409, description = "Email or handle already taken", body = ErrorResponse),
        (status = 410, description = "Expired token", body = ErrorResponse),
        (status = 500, description = "Database or token creation error", body = ErrorResponse)
    )
)]
#[post("/auth/complete-registration")]
pub async fn complete_registration(
    req: HttpRequest,
    state: web::Data<AppState>,
    payload: web::Json<CompleteRegistrationPayload>,
) -> impl Responder {
    let token = payload.token.trim();
    if token.is_empty() {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("token requis".into()),
        });
    }
    if let Err(reason) = validate_password_strength(&payload.password) {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "weak_password".into(),
            details: Some(reason.into()),
        });
    }

    let verification_token = match Uuid::parse_str(token) {
        Ok(value) => value,
        Err(_) => {
            return HttpResponse::BadRequest().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("format de token invalide".into()),
            });
        }
    };
    let verification_token_hash = sha256_hex(&verification_token.to_string());

    let mut tx = match state.db.begin().await {
        Ok(value) => value,
        Err(_) => {
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    let pending = match sqlx::query_as::<_, PendingRegistrationRow>(
        "SELECT fiestaaa_decrypt_text(email_ciphertext) AS email, verification_expires_at
         FROM pending_registrations
         WHERE verification_token_hash = $1
         FOR UPDATE",
    )
    .bind(&verification_token_hash)
    .fetch_optional(&mut *tx)
    .await
    {
        Ok(row) => row,
        Err(_) => {
            let _ = tx.rollback().await;
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    let Some(pending) = pending else {
        let _ = tx.rollback().await;
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("token inconnu".into()),
        });
    };

    if pending.verification_expires_at < OffsetDateTime::now_utc() {
        let _ = sqlx::query(
            "DELETE FROM pending_registrations WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
        )
        .bind(&pending.email)
        .execute(&mut *tx)
        .await;
        let _ = tx.commit().await;
        return HttpResponse::Gone().json(ErrorResponse {
            error: "expired_token".into(),
            details: Some("ce lien de verification a expire".into()),
        });
    }

    match fetch_user_by_email(&state.db, &pending.email).await {
        Ok(Some(_)) => {
            let _ = sqlx::query(
                "DELETE FROM pending_registrations WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
            )
                .bind(&pending.email)
                .execute(&mut *tx)
                .await;
            let _ = tx.commit().await;
            return HttpResponse::Conflict().json(ErrorResponse {
                error: "email_taken".into(),
                details: None,
            });
        }
        Ok(None) => {}
        Err(_) => {
            let _ = tx.rollback().await;
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    }

    let final_handle = match resolve_final_handle(
        state.get_ref(),
        payload
            .handle
            .as_deref()
            .filter(|value| !value.trim().is_empty()),
    )
    .await
    {
        Ok(handle) => handle,
        Err(resp) => {
            let _ = tx.rollback().await;
            return resp;
        }
    };
    let password_hash = match hash_password(&payload.password) {
        Ok(hash) => hash,
        Err(_) => {
            let _ = tx.rollback().await;
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "hash_failed".into(),
                details: None,
            });
        }
    };

    let inserted_user = sqlx::query(
        "INSERT INTO users (email_ciphertext, email_lookup_hash, password_hash, handle)
         VALUES (fiestaaa_encrypt_text($1), fiestaaa_email_lookup($1), $2, $3)
         RETURNING public_id::text AS public_id",
    )
    .bind(&pending.email)
    .bind(&password_hash)
    .bind(&final_handle)
    .fetch_one(&mut *tx)
    .await;

    let inserted_user = match inserted_user {
        Ok(row) => row,
        Err(err) => {
            let _ = tx.rollback().await;
            return match err {
                Error::Database(db_err) if db_err.code().as_deref() == Some("23505") => {
                    let constraint = db_err.constraint().unwrap_or_default();
                    HttpResponse::Conflict().json(ErrorResponse {
                        error: if constraint.contains("handle") {
                            "handle_taken".into()
                        } else {
                            "email_taken".into()
                        },
                        details: None,
                    })
                }
                _ => HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "db_error".into(),
                    details: None,
                }),
            };
        }
    };

    if sqlx::query(
        "DELETE FROM pending_registrations WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind(&pending.email)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return HttpResponse::InternalServerError().json(ErrorResponse {
            error: "db_error".into(),
            details: None,
        });
    }

    if tx.commit().await.is_err() {
        return HttpResponse::InternalServerError().json(ErrorResponse {
            error: "db_error".into(),
            details: None,
        });
    }

    let exp = (now_ts() + 24 * 3600) as usize;
    let claims = Claims {
        session_version: 0,
        sub: inserted_user.get::<String, _>("public_id"),
        handle: final_handle.clone(),
        exp,
    };
    issue_session(&req, &state, claims, pending.email, final_handle).await
}

#[utoipa::path(
    post,
    path = "/auth/oauth/{provider}",
    tag = "auth",
    params(
        ("provider" = String, Path, description = "oauth provider (google)"),
        ("X-Fiestaaa-Auth-Response" = Option<String>, Header, description = "Set to `bearer-refresh` for a renewable native session, or `bearer` for legacy access only. Omit for cookie-only web sessions.")
    ),
    request_body = OAuthPayload,
    responses(
        (status = 200, description = "Valid provider token", body = TokenResponse),
        (status = 400, description = "Invalid payload or provider", body = ErrorResponse),
        (status = 401, description = "Invalid provider token", body = ErrorResponse),
        (status = 500, description = "Database or token creation error", body = ErrorResponse)
    )
)]
#[post("/auth/oauth/{provider}")]
pub async fn oauth_login(
    req: HttpRequest,
    state: web::Data<AppState>,
    path: web::Path<OAuthPath>,
    payload: web::Json<OAuthPayload>,
) -> HttpResponse {
    let provider = path.into_inner().provider.to_lowercase();
    if let Err(resp) =
        enforce_auth_rate_limit(&req, state.get_ref(), &format!("oauth:{provider}")).await
    {
        return resp;
    }
    match provider.as_str() {
        "google" => oauth_google(req, state, payload.into_inner()).await,
        "apple" => oauth_apple(req, state, payload.into_inner()).await,
        _ => {
            observability::record_auth_error("unsupported_oauth_provider");
            HttpResponse::BadRequest().json(ErrorResponse {
                error: "unsupported_provider".into(),
                details: Some("provider must be 'google' ou 'apple'".into()),
            })
        }
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct OAuthUserRow {
    suspended: bool,
    session_version: i64,
    id: i64,
    public_id: Uuid,
    email: String,
    handle: String,
}

fn normalize_provider_email(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_lowercase())
}

fn json_truthy(value: Option<&serde_json::Value>) -> bool {
    match value {
        Some(serde_json::Value::Bool(flag)) => *flag,
        Some(serde_json::Value::String(flag)) => flag.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn google_subject(token_info: &serde_json::Value) -> Option<String> {
    token_info
        .get("sub")
        .or_else(|| token_info.get("user_id"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

async fn fetch_google_userinfo(
    state: &web::Data<AppState>,
    access_token: &str,
) -> Option<serde_json::Value> {
    let response = state
        .http_client
        .get(state.google_userinfo_url.as_str())
        .bearer_auth(access_token)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<serde_json::Value>().await.ok()
}

async fn fetch_oauth_user_by_identity(
    db: &PgPool,
    provider: &str,
    provider_subject: &str,
) -> Result<Option<OAuthUserRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthUserRow>(
        "SELECT u.id,
                u.public_id,
                fiestaaa_decrypt_text(u.email_ciphertext) AS email,
                u.handle, u.session_version, u.suspended
         FROM oauth_identities oi
         JOIN users u ON u.id = oi.user_id
         WHERE oi.provider = $1
           AND fiestaaa_lookup_matches(oi.provider_subject_lookup_hash, $2)",
    )
    .bind(provider)
    .bind(provider_subject)
    .fetch_optional(db)
    .await
}

async fn touch_oauth_identity(
    db: &PgPool,
    provider: &str,
    provider_subject: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE oauth_identities
         SET last_login_at = NOW()
         WHERE provider = $1
           AND fiestaaa_lookup_matches(provider_subject_lookup_hash, $2)",
    )
    .bind(provider)
    .bind(provider_subject)
    .execute(db)
    .await?;
    Ok(())
}

async fn fetch_user_by_email(
    db: &PgPool,
    email: &str,
) -> Result<Option<OAuthUserRow>, sqlx::Error> {
    sqlx::query_as::<_, OAuthUserRow>(
        "SELECT id,
                public_id,
                fiestaaa_decrypt_text(email_ciphertext) AS email,
                handle, session_version, suspended
         FROM users
         WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind(email)
    .fetch_optional(db)
    .await
}

async fn create_oauth_user(
    state: &web::Data<AppState>,
    email: &str,
) -> Result<OAuthUserRow, HttpResponse> {
    let new_handle = match generate_unique_handle(&state.db).await {
        Ok(handle) => handle,
        Err(_) => {
            return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                error: "handle_generation_failed".into(),
                details: None,
            }));
        }
    };
    let password = random_password_token();
    let hash = match hash_password(&password) {
        Ok(hash) => hash,
        Err(_) => {
            return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                error: "hash_failed".into(),
                details: None,
            }));
        }
    };

    let inserted = sqlx::query_as::<_, OAuthUserRow>(
        "INSERT INTO users (email_ciphertext, email_lookup_hash, handle, password_hash, password_login_enabled)
         VALUES (fiestaaa_encrypt_text($1), fiestaaa_email_lookup($1), $2, $3, FALSE)
         RETURNING id,
                   public_id,
                   fiestaaa_decrypt_text(email_ciphertext) AS email,
                   handle, session_version, suspended",
    )
    .bind(email)
    .bind(&new_handle)
    .bind(&hash)
    .fetch_one(&state.db)
    .await;

    match inserted {
        Ok(user) => Ok(user),
        Err(Error::Database(db_err)) if db_err.code().as_deref() == Some("23505") => {
            match fetch_user_by_email(&state.db, email).await {
                Ok(Some(user)) => Ok(user),
                _ => Err(HttpResponse::InternalServerError().json(ErrorResponse {
                    error: "db_error".into(),
                    details: None,
                })),
            }
        }
        Err(_) => Err(HttpResponse::InternalServerError().json(ErrorResponse {
            error: "db_error".into(),
            details: None,
        })),
    }
}

async fn resolve_oauth_user(
    state: &web::Data<AppState>,
    provider: &str,
    provider_subject: &str,
    email: Option<String>,
) -> Result<OAuthUserRow, HttpResponse> {
    match fetch_oauth_user_by_identity(&state.db, provider, provider_subject).await {
        Ok(Some(user)) => {
            let _ = touch_oauth_identity(&state.db, provider, provider_subject).await;
            return Ok(user);
        }
        Ok(None) => {}
        Err(_) => {
            return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            }));
        }
    }

    let Some(email) = email else {
        return Err(HttpResponse::Unauthorized().json(ErrorResponse {
            error: "email_required".into(),
            details: Some("Email absent de l'identite OAuth verifiee".into()),
        }));
    };

    let user = match fetch_user_by_email(&state.db, &email).await {
        Ok(Some(user)) => user,
        Ok(None) => create_oauth_user(state, &email).await?,
        Err(_) => {
            return Err(HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            }));
        }
    };

    let insert_identity = sqlx::query(
        "INSERT INTO oauth_identities (
            provider,
            provider_subject_ciphertext,
            provider_subject_lookup_hash,
            user_id
         )
         VALUES ($1, fiestaaa_encrypt_text($2), fiestaaa_lookup_text($2), $3)
         ON CONFLICT (provider, provider_subject_lookup_hash) DO NOTHING",
    )
    .bind(provider)
    .bind(provider_subject)
    .bind(user.id)
    .execute(&state.db)
    .await;
    if insert_identity.is_err() {
        return Err(HttpResponse::InternalServerError().json(ErrorResponse {
            error: "db_error".into(),
            details: None,
        }));
    }
    let _ = sqlx::query(
        "DELETE FROM pending_registrations WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind(&email)
    .execute(&state.db)
    .await;

    match fetch_oauth_user_by_identity(&state.db, provider, provider_subject).await {
        Ok(Some(user)) => {
            let _ = touch_oauth_identity(&state.db, provider, provider_subject).await;
            Ok(user)
        }
        _ => Err(HttpResponse::InternalServerError().json(ErrorResponse {
            error: "db_error".into(),
            details: None,
        })),
    }
}

async fn oauth_google(
    req: HttpRequest,
    state: web::Data<AppState>,
    payload: OAuthPayload,
) -> HttpResponse {
    let id_token = payload
        .id_token
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let access_token = payload
        .access_token
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if id_token.is_none() && access_token.is_none() {
        return HttpResponse::BadRequest().json(ErrorResponse {
            error: "invalid_payload".into(),
            details: Some("idToken ou accessToken requis".into()),
        });
    }

    let mut allowed_aud = Vec::new();
    if let Some(web_id) = state.google_client_id.as_ref() {
        allowed_aud.push(web_id.as_str());
    }
    if let Some(android_id) = state.google_android_client_id.as_ref() {
        allowed_aud.push(android_id.as_str());
    }
    if let Some(ios_id) = state.google_ios_client_id.as_ref() {
        allowed_aud.push(ios_id.as_str());
    }
    if allowed_aud.is_empty() {
        return HttpResponse::InternalServerError().json(ErrorResponse {
            error: "oauth_not_configured".into(),
            details: Some("aucun FIESTAAA_GOOGLE_*_CLIENT_ID defini (WEB/ANDROID/IOS)".into()),
        });
    }

    let mut query = Vec::new();
    if let Some(idt) = id_token {
        query.push(("id_token", idt));
    }
    if let Some(at) = access_token {
        query.push(("access_token", at));
    }

    let token_info = match state
        .http_client
        .get(state.google_tokeninfo_url.as_str())
        .query(&query)
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => match resp.json::<serde_json::Value>().await {
            Ok(v) => v,
            Err(_) => {
                return HttpResponse::Unauthorized().json(ErrorResponse {
                    error: "invalid_token".into(),
                    details: Some("Réponse Google invalide".into()),
                });
            }
        },
        _ => {
            return HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("Échec vérification Google".into()),
            });
        }
    };

    // tokeninfo returns `aud` for id_tokens and `audience` for access_tokens.
    let aud = token_info
        .get("aud")
        .or_else(|| token_info.get("audience"))
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if !allowed_aud.contains(&aud) {
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("aud mismatch".into()),
        });
    }
    if id_token.is_some() {
        let issuer = token_info.get("iss").and_then(|value| value.as_str());
        if !matches!(
            issuer,
            Some("accounts.google.com") | Some("https://accounts.google.com")
        ) {
            return HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("issuer Google invalide".into()),
            });
        }
    }

    let mut userinfo = None;
    let mut provider_subject = google_subject(&token_info);
    if provider_subject.is_none()
        && let Some(token) = access_token
    {
        userinfo = fetch_google_userinfo(&state, token).await;
        provider_subject = userinfo.as_ref().and_then(google_subject);
    }
    let Some(provider_subject) = provider_subject else {
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("subject Google manquant".into()),
        });
    };

    let mut verified_email =
        normalize_provider_email(token_info.get("email").and_then(|value| value.as_str()))
            .filter(|_| json_truthy(token_info.get("email_verified")));
    if verified_email.is_none()
        && let Some(token) = access_token
    {
        if userinfo.is_none() {
            userinfo = fetch_google_userinfo(&state, token).await;
        }
        verified_email = userinfo.as_ref().and_then(|profile| {
            normalize_provider_email(profile.get("email").and_then(|value| value.as_str()))
                .filter(|_| json_truthy(profile.get("email_verified")))
        });
    }

    let user = match resolve_oauth_user(&state, "google", &provider_subject, verified_email).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };

    if user.suspended {
        return HttpResponse::Unauthorized().json(json!({"error":"account_unavailable"}));
    }
    let exp = (now_ts() + 24 * 3600) as usize;
    let claims = Claims {
        session_version: user.session_version,
        sub: user.public_id.to_string(),
        handle: user.handle.clone(),
        exp,
    };
    issue_session(&req, &state, claims, user.email, user.handle).await
}

async fn oauth_apple(
    req: HttpRequest,
    state: web::Data<AppState>,
    payload: OAuthPayload,
) -> HttpResponse {
    let mut allowed_aud = Vec::new();
    if let Some(service_id) = state.apple_service_id.as_ref() {
        allowed_aud.push(service_id.as_str());
    }
    if let Some(app_id) = state.apple_app_id.as_ref() {
        allowed_aud.push(app_id.as_str());
    }
    if allowed_aud.is_empty() {
        return HttpResponse::InternalServerError().json(ErrorResponse {
            error: "oauth_not_configured".into(),
            details: Some("FIESTAAA_APPLE_SERVICE_ID ou FIESTAAA_APPLE_APP_ID manquant".into()),
        });
    }
    let id_token = match payload
        .id_token
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        Some(v) => v,
        None => {
            return HttpResponse::BadRequest().json(ErrorResponse {
                error: "invalid_payload".into(),
                details: Some("idToken requis".into()),
            });
        }
    };

    let header = match jsonwebtoken::decode_header(id_token) {
        Ok(h) => h,
        Err(_) => {
            return HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("Header Apple invalide".into()),
            });
        }
    };
    let kid = match header.kid {
        Some(k) => k,
        None => {
            return HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("kid manquant".into()),
            });
        }
    };
    let alg = header.alg;
    if alg != jsonwebtoken::Algorithm::RS256 {
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("alg non supporté".into()),
        });
    }

    let Some(decoding_key) = fetch_apple_decoding_key(&state, &kid).await else {
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "invalid_token".into(),
            details: Some("clé Apple introuvable".into()),
        });
    };

    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.set_audience(&allowed_aud);
    validation.set_issuer(&["https://appleid.apple.com"]);

    let claims = match jsonwebtoken::decode::<AppleClaims>(id_token, &decoding_key, &validation) {
        Ok(data) => data.claims,
        Err(_) => {
            return HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_token".into(),
                details: Some("JWT Apple invalide".into()),
            });
        }
    };

    let verified_email = normalize_provider_email(claims.email.as_deref())
        .filter(|_| json_truthy(claims.email_verified.as_ref()));
    let user = match resolve_oauth_user(&state, "apple", &claims.sub, verified_email).await {
        Ok(user) => user,
        Err(resp) => return resp,
    };

    if let Some(code) = payload.authorization_code.as_deref()
        && let Err(error) =
            crate::apple::save_code(&state, user.id, &claims, code, payload.android).await
    {
        return HttpResponse::ServiceUnavailable().json(json!({"error":error}));
    }
    if user.suspended {
        return HttpResponse::Unauthorized().json(json!({"error":"account_unavailable"}));
    }
    let exp = (now_ts() + 24 * 3600) as usize;
    let claims = Claims {
        session_version: user.session_version,
        sub: user.public_id.to_string(),
        handle: user.handle.clone(),
        exp,
    };
    issue_session(&req, &state, claims, user.email, user.handle).await
}

#[derive(serde::Deserialize)]
struct AppleJwk {
    kid: String,
    n: String,
    e: String,
}

#[derive(serde::Deserialize)]
struct AppleJwkSet {
    keys: Vec<AppleJwk>,
}

pub(crate) async fn fetch_apple_decoding_key(
    state: &web::Data<AppState>,
    kid: &str,
) -> Option<jsonwebtoken::DecodingKey> {
    fetch_apple_decoding_key_from(&state.apple_jwks_url, kid).await
}

const APPLE_KEYS: &str = "https://appleid.apple.com/auth/keys";

fn apple_keys_endpoint(url: &str) -> Option<reqwest::Url> {
    if url == APPLE_KEYS {
        return reqwest::Url::parse(APPLE_KEYS).ok();
    }
    // Integration tests inject an ephemeral loopback server via AppState.
    let (port, path) = url.strip_prefix("http://127.0.0.1:")?.split_once('/')?;
    let port = port.parse::<std::num::NonZeroU16>().ok()?;
    match path {
        "keys" => reqwest::Url::parse(&format!("http://127.0.0.1:{port}/keys")).ok(),
        "apple/keys" => reqwest::Url::parse(&format!("http://127.0.0.1:{port}/apple/keys")).ok(),
        _ => None,
    }
}

pub(crate) async fn fetch_apple_decoding_key_from(
    jwks_url: &str,
    kid: &str,
) -> Option<jsonwebtoken::DecodingKey> {
    static CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("Apple JWKS client")
    });
    let resp = CLIENT
        .get(apple_keys_endpoint(jwks_url)?)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let jwks: AppleJwkSet = resp.json().await.ok()?;
    let key = jwks.keys.into_iter().find(|k| k.kid == kid)?;
    jsonwebtoken::DecodingKey::from_rsa_components(&key.n, &key.e).ok()
}

#[utoipa::path(
    post,
    path = "/auth/logout",
    tag = "auth",
    request_body(content = Option<crate::models::RefreshSessionPayload>, description = "Native clients send refresh_token to revoke the device session; optional for legacy/cookie sessions."),
    responses(
        (status = 200, description = "Session invalidated", body = StatusResponse)
    )
)]
#[post("/auth/logout")]
pub async fn logout(
    state: web::Data<AppState>,
    req: HttpRequest,
    payload: Option<web::Json<crate::models::RefreshSessionPayload>>,
) -> impl Responder {
    if let Some(token) = payload.as_ref().and_then(|p| p.refresh_token.as_deref())
        && sqlx::query(
            "DELETE FROM mobile_sessions WHERE token_hash = $1 OR previous_token_hash = $1",
        )
        .bind(sha256_hex(token))
        .execute(&state.db)
        .await
        .is_err()
    {
        return session_db_error();
    }
    if let Err(resp) = revoke_auth_token_from_request(&req, &state.db, &state.jwt_secret).await {
        return resp;
    }
    let secure_cookie = should_secure_cookie(&req, &state.app_base_url, state.trust_proxy_headers);
    HttpResponse::Ok()
        .append_header((
            SET_COOKIE,
            build_cleared_session_cookie(secure_cookie).to_string(),
        ))
        .json(StatusResponse {
            status: "logged_out".into(),
        })
}

#[utoipa::path(
    post,
    path = "/auth/login",
    tag = "auth",
    params(
        ("X-Fiestaaa-Auth-Response" = Option<String>, Header, description = "Set to `bearer-refresh` for a renewable native session, or `bearer` for legacy access only. Omit for cookie-only web sessions.")
    ),
    request_body = LoginPayload,
    responses(
        (status = 200, description = "Valid credentials", body = TokenResponse),
        (status = 401, description = "Invalid credentials", body = ErrorResponse),
        (status = 500, description = "Database or token creation error", body = ErrorResponse)
    )
)]
#[post("/auth/login")]
pub async fn login(
    req: HttpRequest,
    state: web::Data<AppState>,
    payload: web::Json<LoginPayload>,
) -> impl Responder {
    if let Err(resp) = enforce_auth_rate_limit(&req, state.get_ref(), "login").await {
        return resp;
    }
    let auth_row = match fetch_user_auth(&state.db, &payload.identifier).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            verify_password_for_missing_user(&payload.password);
            observability::record_auth_error("invalid_credentials");
            return HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_credentials".into(),
                details: None,
            });
        }
        Err(_) => {
            observability::record_auth_error("login_db_error");
            return HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            });
        }
    };

    if !verify_password(&auth_row.password_hash, &payload.password) {
        observability::record_auth_error("invalid_credentials");
        return HttpResponse::Unauthorized().json(ErrorResponse {
            error: "invalid_credentials".into(),
            details: None,
        });
    }

    if sqlx::query("UPDATE users SET password_login_enabled = TRUE WHERE id = $1 AND NOT suspended")
        .bind(auth_row.id)
        .execute(&state.db)
        .await
        .map(|r| r.rows_affected())
        .unwrap_or(0)
        != 1
    {
        return HttpResponse::Unauthorized().finish();
    }
    let exp = (now_ts() + 24 * 3600) as usize;
    let claims = Claims {
        session_version: auth_row.session_version,
        sub: auth_row.public_id.to_string(),
        handle: auth_row.handle.clone(),
        exp,
    };
    issue_session(&req, &state, claims, auth_row.email, auth_row.handle).await
}

#[cfg(test)]
mod tests {
    #[test]
    fn restrict_apple_keys_endpoint() {
        assert!(super::apple_keys_endpoint(super::APPLE_KEYS).is_some());
        for url in [
            "https://appleid.apple.com.example.org/auth/keys",
            "https://appleid.apple.com@other.example/auth/keys",
            "http://127.0.0.1:80/other",
            "http://127.0.0.1:80@other.example/keys",
        ] {
            assert!(super::apple_keys_endpoint(url).is_none());
        }
    }

    use super::{
        google_subject, is_valid_registration_email, json_truthy, normalize_provider_email,
    };

    #[test]
    fn registration_email_validation_rejects_malformed_addresses() {
        assert!(is_valid_registration_email("member@example.com"));
        assert!(!is_valid_registration_email("member@example"));
        assert!(!is_valid_registration_email("two@@example.com"));
        assert!(!is_valid_registration_email("space @example.com"));
        assert!(!is_valid_registration_email("member@-example.com"));
    }

    #[test]
    fn normalize_provider_email_trims_and_lowercases() {
        assert_eq!(
            normalize_provider_email(Some("  USER@Example.COM ")).as_deref(),
            Some("user@example.com")
        );
        assert_eq!(normalize_provider_email(Some("   ")), None);
        assert_eq!(normalize_provider_email(None), None);
    }

    #[test]
    fn json_truthy_accepts_boolean_and_string_true() {
        assert!(json_truthy(Some(&serde_json::json!(true))));
        assert!(json_truthy(Some(&serde_json::json!("true"))));
        assert!(!json_truthy(Some(&serde_json::json!(false))));
        assert!(!json_truthy(Some(&serde_json::json!("false"))));
        assert!(!json_truthy(None));
    }

    #[test]
    fn google_subject_prefers_sub_and_rejects_blank_values() {
        assert_eq!(
            google_subject(&serde_json::json!({ "sub": "google-user-123" })).as_deref(),
            Some("google-user-123")
        );
        assert_eq!(
            google_subject(&serde_json::json!({ "user_id": "legacy-user-id" })).as_deref(),
            Some("legacy-user-id")
        );
        assert_eq!(google_subject(&serde_json::json!({ "sub": "   " })), None);
    }
}
