use actix_web::http::header::{AUTHORIZATION, COOKIE};
use actix_web::{
    Error, FromRequest, HttpRequest, HttpResponse, dev::Payload, error::InternalError, web,
};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use cookie::{Cookie, SameSite};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode, errors::ErrorKind,
};
use once_cell::sync::Lazy;
use sqlx::{Pool, Postgres};
use std::{future::Future, pin::Pin};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    handles::{looks_like_email, normalize_handle},
    models::{Claims, ErrorResponse},
    security::sha256_hex,
    state::AppState,
};

const SESSION_COOKIE_NAME: &str = "fiestaaa_session";

#[derive(Debug)]
pub enum AuthError {
    HashFailed,
    JwtFailed,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HashFailed => write!(f, "hashing failed"),
            Self::JwtFailed => write!(f, "jwt encoding failed"),
        }
    }
}

impl std::error::Error for AuthError {}

pub fn now_ts() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

pub fn hash_password(password: &str) -> Result<String, AuthError> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|_| AuthError::HashFailed)
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    if let Ok(parsed) = PasswordHash::new(hash) {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    } else {
        false
    }
}

static DUMMY_PASSWORD_HASH: Lazy<String> = Lazy::new(|| {
    hash_password(&random_password_token())
        .expect("the Argon2 dummy password hash must be creatable")
});

pub fn warm_up_password_verifier() {
    Lazy::force(&DUMMY_PASSWORD_HASH);
}

pub fn verify_password_for_missing_user(password: &str) {
    let _ = verify_password(&DUMMY_PASSWORD_HASH, password);
}

pub fn validate_password_strength(password: &str) -> Result<(), &'static str> {
    if password.len() < 12 {
        return Err("le mot de passe doit contenir au moins 12 caractères");
    }
    let has_upper = password.chars().any(|c| c.is_uppercase());
    let has_lower = password.chars().any(|c| c.is_lowercase());
    let has_digit = password.chars().any(|c| c.is_ascii_digit());
    let has_special = password
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !c.is_whitespace());
    if !(has_upper && has_lower && has_digit && has_special) {
        return Err("inclure une majuscule, une minuscule, un chiffre et un caractère spécial");
    }
    if password.chars().any(|c| c.is_control()) {
        return Err("les caractères de contrôle ne sont pas autorisés");
    }
    Ok(())
}

pub fn random_password_token() -> String {
    format!("oauth-{}", Uuid::new_v4())
}

pub fn session_cookie_name() -> &'static str {
    SESSION_COOKIE_NAME
}

fn header_first_value<'a>(req: &'a HttpRequest, name: &str) -> Option<&'a str> {
    req.headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(',').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn forwarded_proto_is_https(req: &HttpRequest) -> bool {
    if let Some(value) = header_first_value(req, "Forwarded") {
        for part in value.split(';') {
            let mut split = part.splitn(2, '=');
            let key = split.next().map(str::trim);
            let value = split
                .next()
                .map(str::trim)
                .map(|v| v.trim_matches('"'))
                .unwrap_or_default();
            if matches!(key, Some(k) if k.eq_ignore_ascii_case("proto"))
                && value.eq_ignore_ascii_case("https")
            {
                return true;
            }
        }
    }

    matches!(
        header_first_value(req, "X-Forwarded-Proto"),
        Some(value) if value.eq_ignore_ascii_case("https")
    )
}

pub fn should_secure_cookie(
    req: &HttpRequest,
    app_base_url: &str,
    trust_proxy_headers: bool,
) -> bool {
    // Fail closed on missing, malformed or non-local configuration.
    let local_http = reqwest::Url::parse(app_base_url).is_ok_and(|url| {
        url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
    });
    if !local_http {
        return true;
    }

    if let Some(scheme) = req.uri().scheme_str()
        && scheme.eq_ignore_ascii_case("https")
    {
        return true;
    }

    trust_proxy_headers && forwarded_proto_is_https(req)
}

pub fn build_session_cookie(token: &str, secure: bool) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE_NAME, token.to_string()))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .secure(secure)
        .build()
}

pub fn build_cleared_session_cookie(secure: bool) -> Cookie<'static> {
    Cookie::build((SESSION_COOKIE_NAME, ""))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .secure(secure)
        .max_age(Duration::seconds(0))
        .build()
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct UserAuthRow {
    pub id: i64,
    pub public_id: Uuid,
    pub email: String,
    pub handle: String,
    pub password_hash: String,
    pub session_version: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ActiveUserIdentityRow {
    pub id: i64,
    pub public_id: Uuid,
    pub email: String,
    pub handle: String,
    pub avatar_url: Option<String>,
    pub revoked: bool,
    pub session_version: i64,
    pub suspended: bool,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedUser {
    pub session_version: i64,
    pub id: i64,
    pub public_id: Uuid,
    pub email: String,
    pub handle: String,
    pub avatar_url: Option<String>,
    pub exp: usize,
}

pub async fn fetch_user_auth(
    pool: &Pool<Postgres>,
    identifier: &str,
) -> sqlx::Result<Option<UserAuthRow>> {
    let trimmed = identifier.trim();
    if looks_like_email(trimmed) {
        sqlx::query_as::<_, UserAuthRow>(
            "SELECT id,
                    public_id,
                    fiestaaa_decrypt_text(email_ciphertext) AS email,
                    handle,
                    password_hash, session_version
             FROM users
             WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
        )
        .bind(trimmed)
        .fetch_optional(pool)
        .await
    } else {
        let normalized = normalize_handle(trimmed).normalized;
        sqlx::query_as::<_, UserAuthRow>(
            "SELECT id,
                    public_id,
                    fiestaaa_decrypt_text(email_ciphertext) AS email,
                    handle,
                    password_hash, session_version
             FROM users
             WHERE lower(handle)=lower($1)",
        )
        .bind(normalized)
        .fetch_optional(pool)
        .await
    }
}

pub fn encode_jwt(claims: &Claims, secret: &str) -> Result<String, AuthError> {
    encode_session_jwt(claims, secret, None, None)
}

pub fn encode_mobile_jwt(claims: &Claims, secret: &str) -> Result<String, AuthError> {
    encode_session_jwt(claims, secret, Some("mobile"), None)
}

// Refresh and legacy migration deliberately never mint this signed proof.
pub(crate) fn recent_provider_session(req: &HttpRequest, secret: &str) -> Option<String> {
    let token = extract_token_from_auth(req).ok()?;
    let key = DecodingKey::from_secret(secret.as_bytes()).ok()?;
    let data =
        decode::<serde_json::Value>(&token, &key, &Validation::new(Algorithm::HS256)).ok()?;
    let signed_at = data.claims.get("provider_login_at")?.as_u64()?;
    (now_ts().checked_sub(signed_at)? < 900).then(|| token_hash(&token))
}

pub(crate) fn encode_session_jwt(
    claims: &Claims,
    secret: &str,
    session_kind: Option<&str>,
    provider_login_at: Option<u64>,
) -> Result<String, AuthError> {
    // Independent logins/renewals in the same second must not share a token:
    // otherwise revoking one token can also revoke another device's session.
    #[derive(serde::Serialize)]
    struct UniqueClaims<'a> {
        #[serde(flatten)]
        claims: &'a Claims,
        jti: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_kind: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        provider_login_at: Option<u64>,
    }
    let key = EncodingKey::from_secret(secret.as_bytes()).map_err(|_| AuthError::JwtFailed)?;
    encode(
        &Header::new(Algorithm::HS256),
        &UniqueClaims {
            claims,
            jti: Uuid::new_v4().to_string(),
            session_kind,
            provider_login_at,
        },
        &key,
    )
    .map_err(|_| AuthError::JwtFailed)
}

/// Only legacy Bearer credentials can be exchanged without a refresh secret.
/// A short-lived mobile JWT must never mint another long-lived device session.
pub fn is_legacy_bearer(req: &HttpRequest, secret: &str) -> bool {
    let Some(token) = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return false;
    };
    DecodingKey::from_secret(secret.as_bytes())
        .and_then(|key| {
            decode::<serde_json::Value>(token, &key, &Validation::new(Algorithm::HS256))
        })
        .is_ok_and(|data| data.claims.get("session_kind").is_none())
}

pub fn decode_jwt(token: &str, secret: &str) -> Result<Claims, HttpResponse> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    let decoded = DecodingKey::from_secret(secret.as_bytes())
        .and_then(|key| decode::<Claims>(token, &key, &validation));
    match decoded {
        Ok(data) => Ok(data.claims),
        Err(e) => {
            let code = match e.kind() {
                ErrorKind::ExpiredSignature => "token_expired",
                ErrorKind::InvalidToken => "invalid_token",
                _ => "token_error",
            };
            Err(HttpResponse::Unauthorized().json(ErrorResponse {
                error: code.into(),
                details: None,
            }))
        }
    }
}

fn token_hash(token: &str) -> String {
    sha256_hex(token)
}

fn session_cookie_token(req: &HttpRequest) -> Option<String> {
    let mut token = None;
    for header in req.headers().get_all(COOKIE) {
        let value = std::str::from_utf8(header.as_bytes()).ok()?;
        if token.is_none() {
            token = Cookie::split_parse_encoded(value)
                .filter_map(Result::ok)
                .find(|cookie| cookie.name() == SESSION_COOKIE_NAME)
                .map(|cookie| cookie.value().to_owned());
        }
    }
    token
}

pub(crate) fn session_hash(req: &HttpRequest) -> Result<String, HttpResponse> {
    extract_token_from_auth(req).map(|token| token_hash(&token))
}

fn extract_token_from_auth(req: &HttpRequest) -> Result<String, HttpResponse> {
    let header = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if let Some(header_val) = header {
        let prefix = "Bearer ";
        if !header_val.starts_with(prefix) {
            return Err(HttpResponse::Unauthorized().json(ErrorResponse {
                error: "invalid_authorization_scheme".into(),
                details: None,
            }));
        }
        Ok(header_val[prefix.len()..].to_string())
    } else if let Some(token) = session_cookie_token(req) {
        Ok(token)
    } else {
        Err(HttpResponse::Unauthorized().json(ErrorResponse {
            error: "missing_authorization_header".into(),
            details: None,
        }))
    }
}

fn extract_token_from_auth_optional(req: &HttpRequest) -> Option<String> {
    req.headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(ToOwned::to_owned)
        .or_else(|| session_cookie_token(req))
}

pub async fn cleanup_expired_revoked_tokens(db: &Pool<Postgres>) -> sqlx::Result<u64> {
    let result = sqlx::query("DELETE FROM revoked_auth_tokens WHERE expires_at <= NOW()")
        .execute(db)
        .await?;
    Ok(result.rows_affected())
}

async fn find_active_user_by_subject_and_token(
    db: &Pool<Postgres>,
    subject: &str,
    token_hash: &str,
) -> Result<Option<ActiveUserIdentityRow>, sqlx::Error> {
    let trimmed = subject.trim();
    if looks_like_email(trimmed) {
        return sqlx::query_as::<_, ActiveUserIdentityRow>(
            "SELECT u.id,
                    u.public_id,
                    fiestaaa_decrypt_text(u.email_ciphertext) AS email,
                    u.handle,
                    u.avatar_url,
                    u.session_version, u.suspended,
                EXISTS(
                        SELECT 1 FROM revoked_auth_tokens r WHERE r.token_hash = $2
                    ) AS revoked
             FROM users u
             WHERE fiestaaa_email_matches(u.email_lookup_hash, $1)",
        )
        .bind(trimmed)
        .bind(token_hash)
        .fetch_optional(db)
        .await;
    }

    let Ok(public_id) = Uuid::parse_str(trimmed) else {
        return Ok(None);
    };

    sqlx::query_as::<_, ActiveUserIdentityRow>(
        "SELECT u.id,
                u.public_id,
                fiestaaa_decrypt_text(u.email_ciphertext) AS email,
                u.handle,
                u.avatar_url,
                u.session_version, u.suspended,
                EXISTS(
                    SELECT 1 FROM revoked_auth_tokens r WHERE r.token_hash = $2
                ) AS revoked
         FROM users u
         WHERE u.public_id = $1",
    )
    .bind(public_id)
    .bind(token_hash)
    .fetch_optional(db)
    .await
}

fn expiration_timestamp_to_datetime(exp: usize) -> Option<OffsetDateTime> {
    i64::try_from(exp)
        .ok()
        .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
}

pub async fn revoke_auth_token(
    db: &Pool<Postgres>,
    token: &str,
    secret: &str,
) -> Result<(), HttpResponse> {
    let claims = match decode_jwt(token, secret) {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };
    let Some(expires_at) = expiration_timestamp_to_datetime(claims.exp) else {
        return Ok(());
    };

    sqlx::query(
        "INSERT INTO revoked_auth_tokens (token_hash, expires_at)
         VALUES ($1, $2)
         ON CONFLICT (token_hash) DO NOTHING",
    )
    .bind(token_hash(token))
    .bind(expires_at)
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

pub async fn revoke_auth_token_from_request(
    req: &HttpRequest,
    db: &Pool<Postgres>,
    secret: &str,
) -> Result<(), HttpResponse> {
    let Some(token) = extract_token_from_auth_optional(req) else {
        return Ok(());
    };
    revoke_auth_token(db, &token, secret).await
}

pub fn extract_claims_from_auth(req: &HttpRequest, secret: &str) -> Result<Claims, HttpResponse> {
    let token = extract_token_from_auth(req)?;
    decode_jwt(&token, secret)
}

pub async fn extract_verified_claims_from_auth(
    req: &HttpRequest,
    db: &Pool<Postgres>,
    secret: &str,
) -> Result<Claims, HttpResponse> {
    extract_authenticated_user(req, db, secret)
        .await
        .map(|user| Claims {
            session_version: user.session_version,
            sub: user.email,
            handle: user.handle,
            exp: user.exp,
        })
}

pub async fn extract_authenticated_user(
    req: &HttpRequest,
    db: &Pool<Postgres>,
    secret: &str,
) -> Result<AuthenticatedUser, HttpResponse> {
    let token = extract_token_from_auth(req)?;
    let claims = decode_jwt(&token, secret)?;
    let Some(user) = find_active_user_by_subject_and_token(db, &claims.sub, &token_hash(&token))
        .await
        .map_err(|_| {
            HttpResponse::InternalServerError().json(ErrorResponse {
                error: "db_error".into(),
                details: None,
            })
        })?
    else {
        return Err(HttpResponse::Unauthorized().json(ErrorResponse {
            error: "user_not_found".into(),
            details: None,
        }));
    };
    if user.revoked || user.suspended || user.session_version != claims.session_version {
        return Err(HttpResponse::Unauthorized().json(ErrorResponse {
            error: "revoked_token".into(),
            details: None,
        }));
    }
    Ok(AuthenticatedUser {
        session_version: user.session_version,
        id: user.id,
        public_id: user.public_id,
        email: user.email,
        handle: user.handle,
        avatar_url: user.avatar_url,
        exp: claims.exp,
    })
}

pub async fn extract_active_claims_from_auth(
    req: &HttpRequest,
    db: &Pool<Postgres>,
    secret: &str,
) -> Result<Claims, HttpResponse> {
    extract_verified_claims_from_auth(req, db, secret).await
}

impl FromRequest for AuthenticatedUser {
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self, Self::Error>>>>;

    fn from_request(req: &HttpRequest, _payload: &mut Payload) -> Self::Future {
        let req = req.clone();
        let state = req.app_data::<web::Data<AppState>>().cloned();
        Box::pin(async move {
            let Some(state) = state else {
                return Err(actix_web::error::ErrorInternalServerError(
                    "application state unavailable",
                ));
            };
            extract_authenticated_user(&req, &state.db, &state.jwt_secret)
                .await
                .map_err(|response| InternalError::from_response("", response).into())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_cleared_session_cookie, build_session_cookie, hash_password, session_cookie_name,
        should_secure_cookie, validate_password_strength, verify_password,
    };
    use actix_web::{http::header::COOKIE, test::TestRequest};
    use cookie::SameSite;

    #[test]
    fn password_hash_round_trip_verifies_plaintext() {
        let password = &super::random_password_token();
        let hash = hash_password(password).expect("hash");

        assert!(verify_password(&hash, password));
        assert!(!verify_password(&hash, &super::random_password_token()));
        assert_ne!(hash, hash_password(password).expect("fresh random salt"));
    }

    #[test]
    fn password_verification_accepts_legacy_phc_hashes() {
        // Argon2 0.5's PHC test vector: stored hashes must survive the upgrade.
        let hash = "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        assert!(verify_password(hash, "password"));
        assert!(!verify_password(hash, &super::random_password_token()));
        assert!(!verify_password(
            "invalid-phc-hash",
            &super::random_password_token()
        ));
    }

    #[test]
    fn password_strength_requires_length_and_character_diversity() {
        assert!(validate_password_strength("Sup3rSecurePass!").is_ok());
        assert!(validate_password_strength("short").is_err());
        assert!(validate_password_strength("longbutnouppercase1!").is_err());
        assert!(validate_password_strength("LongButNoDigit!").is_err());
    }

    #[test]
    fn secure_cookie_detection_respects_app_url_and_trusted_proxy_headers() {
        let plain_req = TestRequest::default().to_http_request();
        assert!(should_secure_cookie(
            &plain_req,
            "https://fiestaaa.app",
            false
        ));
        assert!(!should_secure_cookie(
            &plain_req,
            "http://localhost:8080",
            false
        ));

        for base in [
            "http://fiestaaa.app",
            "http://localhost.example",
            "http://localhost@other.example",
            "invalid",
            "https://localhost",
        ] {
            let secure = should_secure_cookie(&plain_req, base, false);
            assert_eq!(build_session_cookie("session", secure).secure(), Some(true));
            assert_eq!(build_cleared_session_cookie(secure).secure(), Some(true));
        }
        for base in ["http://127.0.0.1:8080", "http://[::1]:8080"] {
            assert!(!should_secure_cookie(&plain_req, base, false));
        }
        let https_req = TestRequest::default()
            .uri("https://localhost/")
            .to_http_request();
        assert!(should_secure_cookie(&https_req, "http://localhost", false));

        let forwarded_req = TestRequest::default()
            .insert_header(("X-Forwarded-Proto", "https"))
            .to_http_request();
        assert!(!should_secure_cookie(
            &forwarded_req,
            "http://localhost:8080",
            false
        ));
        assert!(should_secure_cookie(
            &forwarded_req,
            "http://localhost:8080",
            true
        ));

        let forwarded_header_req = TestRequest::default()
            .insert_header(("Forwarded", r#"for="127.0.0.1"; proto="https""#))
            .to_http_request();
        assert!(should_secure_cookie(
            &forwarded_header_req,
            "http://localhost:8080",
            true
        ));
    }

    #[test]
    fn session_cookies_use_http_only_lax_site_defaults() {
        let cookie = build_session_cookie("session-token", true);

        assert_eq!(cookie.name(), session_cookie_name());
        assert_eq!(cookie.value(), "session-token");
        assert_eq!(cookie.http_only(), Some(true));
        assert_eq!(cookie.secure(), Some(true));
        assert_eq!(cookie.same_site(), Some(SameSite::Lax));
        assert_eq!(cookie.path(), Some("/"));

        let cleared = build_cleared_session_cookie(false);
        assert_eq!(cleared.name(), session_cookie_name());
        assert_eq!(cleared.value(), "");
        assert_eq!(cleared.http_only(), Some(true));
        assert_eq!(cleared.secure(), Some(false));
        assert!(cleared.max_age().is_some());
    }

    #[test]
    fn session_cookie_lookup_decodes_the_first_match_across_headers() {
        let req = TestRequest::default()
            .append_header((COOKIE, "unrelated=ok; malformed"))
            .append_header((COOKIE, "fiestaaa_session=a%2Eb; fiestaaa_session=other"))
            .to_http_request();

        assert_eq!(super::session_cookie_token(&req).as_deref(), Some("a.b"));
    }
}

#[cfg(test)]
mod session_uniqueness_tests {
    #[test]
    fn independent_sessions_with_identical_claims_have_distinct_tokens() {
        let claims = crate::models::Claims {
            session_version: 0,
            sub: "user".into(),
            exp: (super::now_ts() + 3600) as usize,
            handle: "handle".into(),
        };
        let first = super::encode_jwt(&claims, "secret").unwrap();
        let second = super::encode_jwt(&claims, "secret").unwrap();
        assert_ne!(first, second);
        assert_eq!(super::decode_jwt(&first, "secret").unwrap().sub, "user");
    }
}
