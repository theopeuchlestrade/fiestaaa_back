mod common;

use std::{error::Error, net::SocketAddr, thread::JoinHandle};

use actix_web::{
    App, HttpRequest, HttpResponse, HttpServer,
    dev::ServerHandle,
    http::{StatusCode, header::AUTHORIZATION},
    test, web,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::{
    DB_LOCK, TestOAuthConfig, build_state, build_state_with_oauth_config, obtain_pool, reset_tables,
};
use fiestaaa_back::{
    auth::{decode_jwt, hash_password, now_ts, session_cookie_name, verify_password},
    routes,
    security::sha256_hex,
};
use once_cell::sync::Lazy;
use rand::rngs::SysRng;
use rsa::{PrivateKey, PublicKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

const TEST_GOOGLE_WEB_CLIENT_ID: &str = "fiestaaa-web-client.apps.googleusercontent.com";
const TEST_APPLE_SERVICE_ID: &str = "app.fiestaaa.web";
const TEST_APPLE_KID: &str = "fiestaaa-test-apple-key";

static TEST_APPLE_KEY: Lazy<TestAppleKey> = Lazy::new(TestAppleKey::generate);

struct TestAppleKey {
    modulus: String,
    exponent: String,
    private_der: Vec<u8>,
}

impl TestAppleKey {
    fn generate() -> Self {
        let mut rng = SysRng;
        let private_key = PrivateKey::new(&mut rng, 2048).expect("generate test apple rsa key");
        let public_key = PublicKey::from(&private_key);
        let private_der = private_key
            .to_pkcs1_der()
            .expect("encode test apple rsa key")
            .as_bytes()
            .to_vec();

        Self {
            modulus: URL_SAFE_NO_PAD.encode(public_key.n().to_be_bytes_trimmed_vartime()),
            exponent: URL_SAFE_NO_PAD.encode(public_key.e().to_be_bytes_trimmed_vartime()),
            private_der,
        }
    }
}

async fn overwrite_pending_token_for(pool: &sqlx::PgPool, email: &str) -> sqlx::Result<String> {
    let token = Uuid::new_v4().to_string();
    sqlx::query(
        "UPDATE pending_registrations
         SET verification_token_hash = $1
         WHERE fiestaaa_email_matches(email_lookup_hash, $2)",
    )
    .bind(sha256_hex(&token))
    .bind(email)
    .execute(pool)
    .await
    .map(|_| token)
}

async fn pending_token_for(pool: &sqlx::PgPool, email: &str) -> sqlx::Result<String> {
    overwrite_pending_token_for(pool, email).await
}

async fn pending_token_hash_for(pool: &sqlx::PgPool, email: &str) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "SELECT verification_token_hash
         FROM pending_registrations
         WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind(email)
    .fetch_one(pool)
    .await
}

async fn stored_pending_token_for(pool: &sqlx::PgPool, email: &str) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "SELECT fiestaaa_decrypt_text(verification_token_ciphertext)
         FROM pending_registrations
         WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind(email)
    .fetch_one(pool)
    .await
}

async fn mock_google_tokeninfo(req: HttpRequest) -> HttpResponse {
    let query = req.query_string();
    if query.contains("id_token=valid-google-id-token") {
        return HttpResponse::Ok().json(serde_json::json!({
            "aud": TEST_GOOGLE_WEB_CLIENT_ID,
            "iss": "https://accounts.google.com",
            "sub": "google-id-subject",
            "email": "Google.User@Example.com",
            "email_verified": "true"
        }));
    }
    if query.contains("id_token=wrong-aud-google-id-token") {
        return HttpResponse::Ok().json(serde_json::json!({
            "aud": "another-client.apps.googleusercontent.com",
            "iss": "https://accounts.google.com",
            "sub": "google-wrong-aud",
            "email": "wrong-aud@example.com",
            "email_verified": true
        }));
    }
    if query.contains("id_token=recent-google-id-token")
        || query.contains("access_token=timed-google-access-token")
        || query.contains("access_token=old-google-access-token")
    {
        let issued = if query.contains("old-google") {
            now_ts() - 901
        } else {
            now_ts()
        };
        return HttpResponse::Ok().json(serde_json::json!({
            "aud": TEST_GOOGLE_WEB_CLIENT_ID,
            "iss": "https://accounts.google.com",
            "sub": "google-access-subject",
            "email": "access.user@example.com",
            "email_verified": true,
            "iat": issued.to_string()
        }));
    }
    if query.contains("access_token=valid-google-access-token") {
        return HttpResponse::Ok().json(serde_json::json!({
            "audience": TEST_GOOGLE_WEB_CLIENT_ID,
            "sub": "google-access-subject"
        }));
    }

    HttpResponse::Unauthorized().finish()
}

async fn mock_google_userinfo(req: HttpRequest) -> HttpResponse {
    let auth = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if auth == Some("Bearer valid-google-access-token") {
        return HttpResponse::Ok().json(serde_json::json!({
            "sub": "google-access-subject",
            "email": "Access.User@Example.com",
            "email_verified": true
        }));
    }

    HttpResponse::Unauthorized().finish()
}

async fn mock_apple_keys() -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({
        "keys": [{
            "kid": TEST_APPLE_KID,
            "kty": "RSA",
            "alg": "RS256",
            "use": "sig",
            "n": TEST_APPLE_KEY.modulus.as_str(),
            "e": TEST_APPLE_KEY.exponent.as_str()
        }]
    }))
}

type Mailbox = web::Data<std::sync::Mutex<Option<Value>>>;
async fn mock_link_email(mailbox: Mailbox, mail: web::Json<Value>) -> HttpResponse {
    *mailbox.lock().unwrap() = Some(mail.into_inner());
    HttpResponse::Accepted().finish()
}

struct OAuthMockServer {
    mailbox: Mailbox,
    base_url: String,
    handle: ServerHandle,
    thread: JoinHandle<()>,
}

impl OAuthMockServer {
    async fn stop(self) {
        self.handle.stop(true).await;
        let _ = self.thread.join();
    }
}

fn spawn_oauth_mock_server() -> Result<OAuthMockServer, Box<dyn Error>> {
    let (tx, rx) = std::sync::mpsc::channel::<std::io::Result<(SocketAddr, ServerHandle)>>();
    let mailbox = web::Data::new(std::sync::Mutex::new(None));
    let inbox = mailbox.clone();
    let thread = std::thread::spawn(move || {
        actix_web::rt::System::new().block_on(async move {
            let server = match HttpServer::new(move || {
                App::new()
                    .app_data(inbox.clone())
                    .route("/emails", web::post().to(mock_link_email))
                    .route("/google/tokeninfo", web::get().to(mock_google_tokeninfo))
                    .route("/google/userinfo", web::get().to(mock_google_userinfo))
                    .route("/apple/keys", web::get().to(mock_apple_keys))
            })
            .bind(("127.0.0.1", 0))
            {
                Ok(server) => server,
                Err(err) => {
                    let _ = tx.send(Err(err));
                    return;
                }
            };
            let Some(addr) = server.addrs().first().copied() else {
                let _ = tx.send(Err(std::io::Error::other("oauth mock server did not bind")));
                return;
            };
            let server = server.run();
            let handle = server.handle();
            let _ = tx.send(Ok((addr, handle)));
            let _ = server.await;
        });
    });
    let (addr, handle) = rx.recv()??;
    Ok(OAuthMockServer {
        mailbox,
        base_url: format!("http://{addr}"),
        handle,
        thread,
    })
}

fn oauth_test_config(base_url: &str) -> TestOAuthConfig {
    TestOAuthConfig {
        google_client_id: Some(TEST_GOOGLE_WEB_CLIENT_ID.into()),
        apple_service_id: Some(TEST_APPLE_SERVICE_ID.into()),
        google_tokeninfo_url: Some(format!("{base_url}/google/tokeninfo")),
        google_userinfo_url: Some(format!("{base_url}/google/userinfo")),
        apple_jwks_url: Some(format!("{base_url}/apple/keys")),
        ..TestOAuthConfig::default()
    }
}

#[derive(Serialize)]
struct TestAppleClaims<'a> {
    iat: u64,
    sub: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    email_verified: Option<serde_json::Value>,
    exp: usize,
    iss: &'a str,
    aud: &'a str,
}

fn apple_id_token(aud: &str, sub: &str, email: Option<&str>) -> String {
    apple_id_token_with_exp(aud, sub, email, (now_ts() + 3600) as usize)
}

fn apple_id_token_with_exp(aud: &str, sub: &str, email: Option<&str>, exp: usize) -> String {
    let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
    header.kid = Some(TEST_APPLE_KID.into());
    let claims = TestAppleClaims {
        iat: now_ts(),
        sub,
        email,
        email_verified: email.map(|_| serde_json::json!("true")),
        exp,
        iss: "https://appleid.apple.com",
        aud,
    };
    let key = jsonwebtoken::EncodingKey::from_rsa_der(&TEST_APPLE_KEY.private_der);
    jsonwebtoken::encode(&header, &claims, &key).expect("test apple id token")
}

#[tokio::test]
async fn register_creates_pending_registration_and_completes_user() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let secret = "secret";
    let state = build_state(pool.clone(), secret, &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "Admin@Test.com";
    let password = common::fixture_password();
    let handle = "admin_test";

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email, "password": password }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::CREATED);
    let body: Value = test::read_body_json(resp).await;
    assert!(matches!(
        body.get("status").and_then(|value| value.as_str()),
        Some("verification_email_sent" | "verification_pending")
    ));

    let user_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(user_count.0, 0);

    let (stored_email, stored_hash): (String, String) = sqlx::query_as(
        "SELECT fiestaaa_decrypt_text(email_ciphertext) AS email, password_hash
             FROM pending_registrations",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(stored_email, email.to_lowercase());
    assert_ne!(stored_hash, password);
    assert!(stored_hash.starts_with("$argon2"));

    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(
                serde_json::json!({ "token": overwrite_pending_token_for(&pool, email).await? }),
            )
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let verify_body: Value = test::read_body_json(verify_resp).await;
    assert_eq!(
        verify_body.get("status").and_then(|value| value.as_str()),
        Some("setup_required")
    );

    let user_count_after_verify: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(user_count_after_verify.0, 0);

    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": overwrite_pending_token_for(&pool, email).await?,
                "password": password,
                "handle": handle,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);
    let complete_body: Value = test::read_body_json(complete_resp).await;
    assert_eq!(
        complete_body.get("email").and_then(|value| value.as_str()),
        Some(email.to_lowercase().as_str())
    );
    assert_eq!(
        complete_body.get("handle").and_then(|value| value.as_str()),
        Some(handle)
    );

    let (verified_email, verified_hash, verified_handle): (String, String, String) =
        sqlx::query_as(
            "SELECT fiestaaa_decrypt_text(email_ciphertext) AS email, password_hash, handle
             FROM users",
        )
        .fetch_one(&pool)
        .await?;
    assert_eq!(verified_email, email.to_lowercase());
    assert_ne!(verified_hash, stored_hash);
    assert!(verify_password(&verified_hash, password));
    assert_eq!(verified_handle, handle);

    let pending_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM pending_registrations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(pending_count.0, 0);

    Ok(())
}

#[tokio::test]
async fn register_rejects_invalid_payload() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": "", "password": "short" }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count.0, 0);
    let pending_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM pending_registrations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(pending_count.0, 0);
    Ok(())
}

#[tokio::test]
async fn oauth_google_id_token_creates_user_and_identity() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["oauth_identities", "pending_registrations", "users"],
    )
    .await?;

    let oauth_server = spawn_oauth_mock_server()?;
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&oauth_server.base_url),
    );
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/google")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "idToken": "valid-google-id-token" }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body.get("email").and_then(|value| value.as_str()),
        Some("google.user@example.com")
    );
    assert!(
        body.get("token")
            .and_then(|value| value.as_str())
            .is_some_and(|token| !token.is_empty())
    );

    let user_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(user_count.0, 1);
    let (provider, subject): (String, String) = sqlx::query_as(
        "SELECT provider, fiestaaa_decrypt_text(provider_subject_ciphertext)
         FROM oauth_identities",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(provider, "google");
    assert_eq!(subject, "google-id-subject");

    oauth_server.stop().await;
    Ok(())
}

#[tokio::test]
async fn oauth_google_access_token_uses_userinfo_email() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["oauth_identities", "pending_registrations", "users"],
    )
    .await?;

    let oauth_server = spawn_oauth_mock_server()?;
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&oauth_server.base_url),
    );
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/google")
            .set_json(serde_json::json!({
                "accessToken": "valid-google-access-token"
            }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body.get("email").and_then(|value| value.as_str()),
        Some("access.user@example.com")
    );

    let (provider, subject): (String, String) = sqlx::query_as(
        "SELECT provider, fiestaaa_decrypt_text(provider_subject_ciphertext)
         FROM oauth_identities",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(provider, "google");
    assert_eq!(subject, "google-access-subject");

    oauth_server.stop().await;
    Ok(())
}

#[tokio::test]
async fn oauth_google_rejects_audience_mismatch() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["oauth_identities", "pending_registrations", "users"],
    )
    .await?;

    let oauth_server = spawn_oauth_mock_server()?;
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&oauth_server.base_url),
    );
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/google")
            .set_json(serde_json::json!({ "idToken": "wrong-aud-google-id-token" }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body.get("error").and_then(|value| value.as_str()),
        Some("invalid_token")
    );
    let user_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(user_count.0, 0);

    oauth_server.stop().await;
    Ok(())
}

#[tokio::test]
async fn oauth_apple_reuses_identity_without_email() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["oauth_identities", "pending_registrations", "users"],
    )
    .await?;

    let oauth_server = spawn_oauth_mock_server()?;
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&oauth_server.base_url),
    );
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let first_token = apple_id_token(
        TEST_APPLE_SERVICE_ID,
        "apple-stable-subject",
        Some("Apple.User@Example.com"),
    );
    let first_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/apple")
            .set_json(serde_json::json!({ "idToken": first_token }))
            .to_request(),
    )
    .await;
    assert_eq!(first_resp.status(), StatusCode::OK);
    let first_body: Value = test::read_body_json(first_resp).await;
    assert_eq!(
        first_body.get("email").and_then(|value| value.as_str()),
        Some("apple.user@example.com")
    );
    let public_id = first_body
        .get("public_id")
        .and_then(|value| value.as_str())
        .expect("public_id")
        .to_owned();

    let second_token = apple_id_token(TEST_APPLE_SERVICE_ID, "apple-stable-subject", None);
    let second_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/apple")
            .set_json(serde_json::json!({ "idToken": second_token }))
            .to_request(),
    )
    .await;
    assert_eq!(second_resp.status(), StatusCode::OK);
    let second_body: Value = test::read_body_json(second_resp).await;
    assert_eq!(
        second_body
            .get("public_id")
            .and_then(|value| value.as_str()),
        Some(public_id.as_str())
    );
    assert_eq!(
        second_body.get("email").and_then(|value| value.as_str()),
        Some("apple.user@example.com")
    );

    let user_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(user_count.0, 1);
    let (provider, subject): (String, String) = sqlx::query_as(
        "SELECT provider, fiestaaa_decrypt_text(provider_subject_ciphertext)
         FROM oauth_identities",
    )
    .fetch_one(&pool)
    .await?;
    assert_eq!(provider, "apple");
    assert_eq!(subject, "apple-stable-subject");

    oauth_server.stop().await;
    Ok(())
}

#[tokio::test]
async fn oauth_apple_uses_standard_session_expiry() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["oauth_identities", "pending_registrations", "users"],
    )
    .await?;

    let oauth_server = spawn_oauth_mock_server()?;
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&oauth_server.base_url),
    );
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let apple_exp = (now_ts() + 60) as usize;
    let session_issued_after = now_ts();
    let id_token = apple_id_token_with_exp(
        TEST_APPLE_SERVICE_ID,
        "apple-short-lived-subject",
        Some("Apple.Short@Example.com"),
        apple_exp,
    );
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/apple")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "idToken": id_token }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = test::read_body_json(resp).await;
    let token = body
        .get("token")
        .and_then(|value| value.as_str())
        .expect("token in response");
    let session_claims = match decode_jwt(token, "secret") {
        Ok(claims) => claims,
        Err(_) => panic!("session token should decode"),
    };

    assert!(session_claims.exp > apple_exp);
    assert!(session_claims.exp >= (session_issued_after + 24 * 3600 - 5) as usize);

    oauth_server.stop().await;
    Ok(())
}

#[tokio::test]
async fn oauth_apple_rejects_audience_mismatch() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["oauth_identities", "pending_registrations", "users"],
    )
    .await?;

    let oauth_server = spawn_oauth_mock_server()?;
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&oauth_server.base_url),
    );
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let token = apple_id_token(
        "wrong.service.id",
        "apple-wrong-audience",
        Some("wrong@example.com"),
    );
    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/oauth/apple")
            .set_json(serde_json::json!({ "idToken": token }))
            .to_request(),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body.get("error").and_then(|value| value.as_str()),
        Some("invalid_token")
    );
    let user_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(user_count.0, 0);

    oauth_server.stop().await;
    Ok(())
}

#[tokio::test]
async fn register_hides_duplicate_email_state() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let hash = hash_password(common::fixture_password())?;
    sqlx::query(
        "INSERT INTO users (email_ciphertext, email_lookup_hash, password_hash, handle)
         VALUES (fiestaaa_encrypt_text($1), fiestaaa_email_lookup($1), $2, $3)",
    )
    .bind("dup@example.com")
    .bind(hash)
    .bind("dupuser")
    .execute(&pool)
    .await?;

    let resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({
                "email": "dup@example.com",
                "password": common::fixture_password()
            }))
            .to_request(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body: Value = test::read_body_json(resp).await;
    assert_eq!(
        body.get("status").and_then(|value| value.as_str()),
        Some("verification_pending")
    );

    let pending_count: (i64,) = sqlx::query_as(
        "SELECT COUNT(*)
             FROM pending_registrations
             WHERE fiestaaa_email_matches(email_lookup_hash, $1)",
    )
    .bind("dup@example.com")
    .fetch_one(&pool)
    .await?;
    assert_eq!(pending_count.0, 0);
    Ok(())
}

#[tokio::test]
async fn register_reuses_existing_pending_registration_token() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "dup-pending@example.com";
    let first_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(first_resp.status(), StatusCode::CREATED);
    let first_token = stored_pending_token_for(&pool, email).await?;

    let second_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({
                "email": email,
                "password": "AnotherStr0ng!Pass",
                "handle": "attacker_handle"
            }))
            .to_request(),
    )
    .await;
    assert_eq!(second_resp.status(), StatusCode::CREATED);
    let body: Value = test::read_body_json(second_resp).await;
    assert_eq!(
        body.get("status").and_then(|value| value.as_str()),
        Some("verification_pending")
    );

    let second_token = stored_pending_token_for(&pool, email).await?;
    assert_eq!(second_token, first_token);
    let second_token_hash = pending_token_hash_for(&pool, email).await?;
    assert_eq!(second_token_hash, sha256_hex(&first_token));

    let old_token_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": first_token }))
            .to_request(),
    )
    .await;
    assert_eq!(old_token_resp.status(), StatusCode::OK);
    let old_token_body: Value = test::read_body_json(old_token_resp).await;
    assert_eq!(
        old_token_body
            .get("status")
            .and_then(|value| value.as_str()),
        Some("setup_required")
    );

    let pending_count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM pending_registrations")
        .fetch_one(&pool)
        .await?;
    assert_eq!(pending_count.0, 1);

    Ok(())
}

#[tokio::test]
async fn login_returns_token_for_valid_credentials() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "user@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_payload = serde_json::json!({ "email": email });
    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(&register_payload)
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);
    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    assert_eq!(
        login_resp
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        login_resp
            .headers()
            .get("pragma")
            .and_then(|value| value.to_str().ok()),
        Some("no-cache")
    );

    let json: Value = test::read_body_json(login_resp).await;
    let token = json
        .get("token")
        .and_then(|v| v.as_str())
        .expect("token field in JSON response");
    assert!(!token.is_empty());

    Ok(())
}

#[tokio::test]
async fn login_rejects_invalid_credentials() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "user2@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_payload = serde_json::json!({ "email": email });
    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(&register_payload)
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);
    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let wrong_password_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .set_json(serde_json::json!({ "identifier": email, "password": "wrongpass" }))
            .to_request(),
    )
    .await;
    assert_eq!(wrong_password_resp.status(), StatusCode::UNAUTHORIZED);

    let unknown_user_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .set_json(
                serde_json::json!({ "identifier": "ghost@example.com", "password": "something" }),
            )
            .to_request(),
    )
    .await;
    assert_eq!(unknown_user_resp.status(), StatusCode::UNAUTHORIZED);

    Ok(())
}

#[tokio::test]
async fn login_keeps_pending_registrations_indistinguishable() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "pending@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::UNAUTHORIZED);

    let body: Value = test::read_body_json(login_resp).await;
    assert_eq!(
        body.get("error").and_then(|value| value.as_str()),
        Some("invalid_credentials")
    );

    Ok(())
}

#[tokio::test]
async fn delete_account_removes_user() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let secret = "secret";
    let state = build_state(pool.clone(), secret, &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "delete-me@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);
    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);

    let login_json: Value = test::read_body_json(login_resp).await;
    let token = login_json
        .get("token")
        .and_then(|v| v.as_str())
        .expect("token in response");

    let count_before: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count_before.0, 1);

    let delete_resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri("/me")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(delete_resp.status(), StatusCode::OK);
    let cleared_cookie = delete_resp
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(cleared_cookie.contains(&format!("{}=", session_cookie_name())));
    assert!(cleared_cookie.contains("Max-Age=0"));

    let delete_json: Value = test::read_body_json(delete_resp).await;
    assert_eq!(
        delete_json.get("status").and_then(|v| v.as_str()),
        Some("account_deleted")
    );

    let count_after: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users")
        .fetch_one(&pool)
        .await?;
    assert_eq!(count_after.0, 0);

    Ok(())
}

#[tokio::test]
async fn delete_account_requires_auth() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let no_header_resp =
        test::call_service(&app, test::TestRequest::delete().uri("/me").to_request()).await;
    assert_eq!(no_header_resp.status(), StatusCode::UNAUTHORIZED);

    let invalid_token_resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri("/me")
            .insert_header(("Authorization", "Bearer invalid.token.here"))
            .to_request(),
    )
    .await;
    assert_eq!(invalid_token_resp.status(), StatusCode::UNAUTHORIZED);

    Ok(())
}

#[tokio::test]
async fn delete_account_returns_401_for_missing_user() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["pending_registrations", "users"]).await?;

    let secret = "secret";
    let state = build_state(pool.clone(), secret, &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "ghost@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);
    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_json: Value = test::read_body_json(login_resp).await;
    let token = login_json
        .get("token")
        .and_then(|v| v.as_str())
        .expect("token");

    sqlx::query("DELETE FROM users WHERE fiestaaa_email_matches(email_lookup_hash, $1)")
        .bind(email)
        .execute(&pool)
        .await?;

    let delete_resp = test::call_service(
        &app,
        test::TestRequest::delete()
            .uri("/me")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(delete_resp.status(), StatusCode::UNAUTHORIZED);
    let delete_body: Value = test::read_body_json(delete_resp).await;
    assert_eq!(
        delete_body.get("error").and_then(|value| value.as_str()),
        Some("user_not_found")
    );

    Ok(())
}

#[tokio::test]
async fn login_omits_body_token_without_explicit_bearer_response() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["revoked_auth_tokens", "pending_registrations", "users"],
    )
    .await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "web@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);

    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);

    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    let session_cookie = login_resp
        .headers()
        .get("set-cookie")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(session_cookie.contains(&format!("{}=", session_cookie_name())));

    let login_body: Value = test::read_body_json(login_resp).await;
    assert_eq!(
        login_body.get("token").and_then(|value| value.as_str()),
        Some("")
    );
    assert_eq!(
        login_body.get("email").and_then(|value| value.as_str()),
        Some(email)
    );

    Ok(())
}

#[tokio::test]
async fn logout_revokes_current_token() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &["revoked_auth_tokens", "pending_registrations", "users"],
    )
    .await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "logout@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);

    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);

    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_body: Value = test::read_body_json(login_resp).await;
    let token = login_body
        .get("token")
        .and_then(|value| value.as_str())
        .expect("token in response")
        .to_string();

    let logout_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/logout")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(logout_resp.status(), StatusCode::OK);

    let me_resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/me")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(me_resp.status(), StatusCode::UNAUTHORIZED);
    let me_body: Value = test::read_body_json(me_resp).await;
    assert_eq!(
        me_body.get("error").and_then(|value| value.as_str()),
        Some("revoked_token")
    );

    Ok(())
}

#[tokio::test]
async fn deleted_user_token_cannot_access_events() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        eprintln!("Skipping auth tests: FIESTAAA_SKIP_DB_TESTS=1");
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(
        &pool,
        &[
            "revoked_auth_tokens",
            "pending_registrations",
            "invitations",
            "events",
            "users",
        ],
    )
    .await?;

    let state = build_state(pool.clone(), "secret", &[]);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;

    let email = "deleted-owner@example.com";
    let password = "MyStr0ng!Pass#2025";

    let register_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/register")
            .set_json(serde_json::json!({ "email": email }))
            .to_request(),
    )
    .await;
    assert_eq!(register_resp.status(), StatusCode::CREATED);

    let verify_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/verify-email")
            .set_json(serde_json::json!({ "token": pending_token_for(&pool, email).await? }))
            .to_request(),
    )
    .await;
    assert_eq!(verify_resp.status(), StatusCode::OK);

    let complete_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/complete-registration")
            .set_json(serde_json::json!({
                "token": pending_token_for(&pool, email).await?,
                "password": password,
            }))
            .to_request(),
    )
    .await;
    assert_eq!(complete_resp.status(), StatusCode::OK);

    let login_resp = test::call_service(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(serde_json::json!({ "identifier": email, "password": password }))
            .to_request(),
    )
    .await;
    assert_eq!(login_resp.status(), StatusCode::OK);
    let login_body: Value = test::read_body_json(login_resp).await;
    let token = login_body
        .get("token")
        .and_then(|value| value.as_str())
        .expect("token in response")
        .to_string();

    sqlx::query("DELETE FROM users WHERE fiestaaa_email_matches(email_lookup_hash, $1)")
        .bind(email)
        .execute(&pool)
        .await?;

    let events_resp = test::call_service(
        &app,
        test::TestRequest::get()
            .uri("/events")
            .insert_header(("Authorization", format!("Bearer {}", token)))
            .to_request(),
    )
    .await;
    assert_eq!(events_resp.status(), StatusCode::UNAUTHORIZED);
    let events_body: Value = test::read_body_json(events_resp).await;
    assert_eq!(
        events_body.get("error").and_then(|value| value.as_str()),
        Some("user_not_found")
    );

    Ok(())
}

const LINK_REQUEST: &str = "/me/password-link/request";
const LINK_CONFIRM: &str = "/me/password-link/confirm";
const RELAY: &str = "relay@privaterelay.appleid.com";

fn apple_login(subject: &str) -> test::TestRequest {
    test::TestRequest::post().uri("/auth/oauth/apple")
        .insert_header(("X-Fiestaaa-Auth-Response","bearer-refresh"))
        .set_json(serde_json::json!({"idToken":apple_id_token(TEST_APPLE_SERVICE_ID,subject,Some(RELAY))}))
}
fn link_call(uri: &str, token: &str, body: Value) -> test::TestRequest {
    test::TestRequest::post()
        .uri(uri)
        .insert_header((AUTHORIZATION, format!("Bearer {token}")))
        .set_json(body)
}
fn authenticated_get(uri: &str, token: &str) -> test::TestRequest {
    test::TestRequest::get()
        .uri(uri)
        .insert_header((AUTHORIZATION, format!("Bearer {token}")))
}
fn linking_state(
    pool: &sqlx::PgPool,
    server: &OAuthMockServer,
) -> web::Data<fiestaaa_back::state::AppState> {
    let state = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&server.base_url),
    );
    let mut inner = state.into_inner();
    let cfg = std::sync::Arc::get_mut(&mut inner).unwrap();
    cfg.password_link_mail_url = Some(format!("{}/emails", server.base_url));
    cfg.invitation_email_sender = Some("test@example.invalid".into());
    cfg.invitation_email_api_key = Some(Uuid::new_v4().to_string());
    web::Data::from(inner)
}
fn take_code(server: &OAuthMockServer) -> String {
    let mail = server.mailbox.lock().unwrap().take().unwrap();
    assert_eq!(mail["to"], serde_json::json!([RELAY]));
    let code = mail["text"]
        .as_str()
        .unwrap()
        .split_whitespace()
        .find(|v| v.len() == 8 && v.bytes().all(|c| c.is_ascii_digit()))
        .unwrap();
    code.to_owned()
}

#[tokio::test]
async fn password_link_relay_preserves_membership_and_revokes_all_sessions()
-> Result<(), Box<dyn Error>> {
    use serde_json::json;
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["users"]).await?;
    let server = spawn_oauth_mock_server()?;
    let state = linking_state(&pool, &server);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;
    let session: Value =
        test::call_and_read_body_json(&app, apple_login("existing").to_request()).await;
    let token = session["token"].as_str().unwrap();
    let id = &session["public_id"];
    let methods: Value = test::call_and_read_body_json(
        &app,
        authenticated_get("/me/login-methods", token).to_request(),
    )
    .await;
    assert_eq!(
        methods,
        json!({"password_enabled":false,"can_add_password":true})
    );
    let event:i64=sqlx::query_scalar("INSERT INTO events(name_event,description,owner_user_id,date_event,start_time,address_ciphertext) SELECT 'Shared','test',id,CURRENT_DATE + 1,'12:00',fiestaaa_encrypt_text('test') FROM users RETURNING event_id").fetch_one(&pool).await?;
    sqlx::query(
        "INSERT INTO invitations(event_id,user_id,status) SELECT $1,id,'Accepted' FROM users",
    )
    .bind(event)
    .execute(&pool)
    .await?;
    let request = || link_call(LINK_REQUEST, token, json!({"public_id":id})).to_request();
    let (a, b) = tokio::join!(
        test::call_service(&app, request()),
        test::call_service(&app, request())
    );
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [202, 429]);
    let code = take_code(&server);
    let confirm = |credential: &str| {
        link_call(
            LINK_CONFIRM,
            credential,
            json!({"public_id":id,"code":code,"password":common::fixture_password()}),
        )
        .to_request()
    };
    let second: Value =
        test::call_and_read_body_json(&app, apple_login("existing").to_request()).await;
    let other = second["token"].as_str().unwrap();
    assert_eq!(test::call_service(&app, confirm(other)).await.status(), 400);
    let (a, b) = tokio::join!(
        test::call_service(&app, confirm(token)),
        test::call_service(&app, confirm(token))
    );
    let success = if a.status() == 200 {
        assert_ne!(b.status(), 200);
        a
    } else {
        assert_eq!(b.status(), 200);
        b
    };
    assert!(success.headers().contains_key("set-cookie"));
    assert_eq!(test::call_service(&app, confirm(token)).await.status(), 401);
    assert_eq!(
        test::call_service(&app, authenticated_get("/me", other).to_request())
            .await
            .status(),
        401
    );
    let refresh = test::TestRequest::post()
        .uri("/auth/refresh")
        .insert_header(("X-Fiestaaa-Auth-Response", "bearer-refresh"))
        .set_json(json!({"refresh_token":session["refresh_token"]}))
        .to_request();
    assert_eq!(test::call_service(&app, refresh).await.status(), 401);
    // Legacy native login using the existing handle still returns a bearer.
    let login: Value = test::call_and_read_body_json(
        &app,
        test::TestRequest::post()
            .uri("/auth/login")
            .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
            .set_json(json!({"identifier":session["handle"],"password":common::fixture_password()}))
            .to_request(),
    )
    .await;
    assert_eq!(&login["public_id"], id);
    let fresh = login["token"].as_str().unwrap();
    assert_eq!(
        test::call_service(
            &app,
            authenticated_get(&format!("/events/{event}"), fresh).to_request()
        )
        .await
        .status(),
        200
    );
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM invitations i JOIN users u ON i.user_id=u.id WHERE u.public_id=$1 AND event_id=$2 AND status='Accepted'").bind(Uuid::parse_str(id.as_str().unwrap())?).bind(event).fetch_one(&pool).await?;
    assert_eq!(count, 1);
    let provider: Value =
        test::call_and_read_body_json(&app, apple_login("existing").to_request()).await;
    assert_eq!(&provider["public_id"], id);
    assert_eq!(
        test::call_service(&app, confirm(provider["token"].as_str().unwrap()))
            .await
            .status(),
        409
    );
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn password_link_rejects_collision_renewal_expiry_and_suspension()
-> Result<(), Box<dyn Error>> {
    use serde_json::json;
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["users"]).await?;
    let server = spawn_oauth_mock_server()?;
    let state = linking_state(&pool, &server);
    let app = test::init_service(App::new().app_data(state).configure(routes::configure)).await;
    let session: Value =
        test::call_and_read_body_json(&app, apple_login("original").to_request()).await;
    let token = session["token"].as_str().unwrap();
    let id = &session["public_id"];
    let collision = test::call_service(&app, apple_login("different").to_request()).await;
    assert_eq!(collision.status(), 401);
    let body: Value = test::read_body_json(collision).await;
    assert_eq!(body["error"], "invalid_credentials");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM oauth_identities")
            .fetch_one(&pool)
            .await?,
        1
    );
    let request = |credential: &str| {
        link_call(LINK_REQUEST, credential, json!({"public_id":id})).to_request()
    };
    assert_eq!(
        test::call_service(
            &app,
            test::TestRequest::post()
                .uri(LINK_REQUEST)
                .set_json(json!({"public_id":id}))
                .to_request()
        )
        .await
        .status(),
        401
    );
    for email in [RELAY, "unknown@example.invalid"] {
        let reset = test::TestRequest::post()
            .uri("/auth/password-reset/request")
            .set_json(json!({"email":email}))
            .to_request();
        assert_eq!(test::call_service(&app, reset).await.status(), 202);
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM password_resets")
            .fetch_one(&pool)
            .await?,
        0
    );
    let mut stale = json!(decode_jwt(token, "secret").unwrap());
    stale["provider_login_at"] = json!(now_ts() - 901);
    let stale_token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &stale,
        &jsonwebtoken::EncodingKey::from_secret(b"secret")?,
    )?;
    assert_eq!(
        test::call_service(&app, request(&stale_token))
            .await
            .status(),
        403
    );
    let migration = test::TestRequest::post()
        .uri("/auth/refresh")
        .insert_header((AUTHORIZATION, format!("Bearer {stale_token}")))
        .insert_header(("X-Fiestaaa-Auth-Response", "bearer-refresh"))
        .set_json(json!({}))
        .to_request();
    let migrated: Value = test::call_and_read_body_json(&app, migration).await;
    assert_eq!(
        test::call_service(&app, request(migrated["token"].as_str().unwrap()))
            .await
            .status(),
        403
    );
    sqlx::query("UPDATE mobile_sessions SET created_at=NOW()-INTERVAL '1 day'")
        .execute(&pool)
        .await?;
    let refresh = test::TestRequest::post()
        .uri("/auth/refresh")
        .insert_header(("X-Fiestaaa-Auth-Response", "bearer-refresh"))
        .set_json(json!({"refresh_token":session["refresh_token"]}))
        .to_request();
    let refreshed: Value = test::call_and_read_body_json(&app, refresh).await;
    assert_eq!(
        test::call_service(&app, request(refreshed["token"].as_str().unwrap()))
            .await
            .status(),
        403
    );
    assert_eq!(
        test::call_service(
            &app,
            link_call(LINK_REQUEST, token, json!({"public_id":Uuid::new_v4()})).to_request()
        )
        .await
        .status(),
        409
    );
    assert_eq!(test::call_service(&app, request(token)).await.status(), 202);
    let code = take_code(&server);
    let confirm = |code: &str, pass: &str| {
        link_call(
            LINK_CONFIRM,
            token,
            json!({"public_id":id,"code":code,"password":pass}),
        )
        .to_request()
    };
    assert_eq!(
        test::call_service(&app, confirm(&code, "short"))
            .await
            .status(),
        400
    );
    let password = common::fixture_password();
    let wrong = if code == "00000000" {
        "00000001"
    } else {
        "00000000"
    };
    for _ in 0..5 {
        assert_eq!(
            test::call_service(&app, confirm(wrong, password))
                .await
                .status(),
            400
        );
    }
    assert_eq!(
        test::call_service(&app, confirm(&code, password))
            .await
            .status(),
        400
    );
    sqlx::query("UPDATE password_link_challenges SET requested_at=NOW()-INTERVAL '2 minutes'")
        .execute(&pool)
        .await?;
    assert_eq!(test::call_service(&app, request(token)).await.status(), 202);
    let code = take_code(&server);
    sqlx::query("UPDATE password_link_challenges SET expires_at=NOW()-INTERVAL '1 minute'")
        .execute(&pool)
        .await?;
    assert_eq!(
        test::call_service(&app, confirm(&code, password))
            .await
            .status(),
        400
    );
    sqlx::query("UPDATE users SET suspended=TRUE")
        .execute(&pool)
        .await?;
    assert_eq!(
        test::call_service(&app, confirm(&code, password))
            .await
            .status(),
        401
    );
    assert_eq!(test::call_service(&app, request(token)).await.status(), 401);
    assert!(
        !sqlx::query_scalar::<_, bool>("SELECT password_login_enabled FROM users")
            .fetch_one(&pool)
            .await?
    );
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn password_link_is_opt_in_and_mail_failure_invalidates_the_challenge()
-> Result<(), Box<dyn Error>> {
    use serde_json::json;
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["users"]).await?;
    let server = spawn_oauth_mock_server()?;
    let disabled = build_state_with_oauth_config(
        pool.clone(),
        "secret",
        &[],
        oauth_test_config(&server.base_url),
    );
    let app = test::init_service(App::new().app_data(disabled).configure(routes::configure)).await;
    let session: Value =
        test::call_and_read_body_json(&app, apple_login("existing").to_request()).await;
    let token = session["token"].as_str().unwrap();
    let methods: Value = test::call_and_read_body_json(
        &app,
        authenticated_get("/me/login-methods", token).to_request(),
    )
    .await;
    assert_eq!(
        methods,
        json!({"password_enabled":false,"can_add_password":false})
    );
    let request = || {
        test::TestRequest::post()
            .uri(LINK_REQUEST)
            .insert_header(("Cookie", format!("{}={token}", session_cookie_name())))
            .set_json(json!({"public_id":session["public_id"]}))
            .to_request()
    };
    assert_eq!(test::call_service(&app, request()).await.status(), 503);
    let mut broken = linking_state(&pool, &server).into_inner();
    std::sync::Arc::get_mut(&mut broken)
        .unwrap()
        .password_link_mail_url = Some(format!("{}/unavailable", server.base_url));
    let app = test::init_service(
        App::new()
            .app_data(web::Data::from(broken))
            .configure(routes::configure),
    )
    .await;
    assert_eq!(test::call_service(&app, request()).await.status(), 503);
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT expires_at<=NOW() FROM password_link_challenges")
            .fetch_one(&pool)
            .await?
    );
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn password_link_google_requires_verified_issuance_even_after_new_login()
-> Result<(), Box<dyn Error>> {
    use serde_json::json;
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    reset_tables(&pool, &["users"]).await?;
    let server = spawn_oauth_mock_server()?;
    let app = test::init_service(
        App::new()
            .app_data(linking_state(&pool, &server))
            .configure(routes::configure),
    )
    .await;
    let mut account = None;
    for (payload, expected) in [
        (json!({"accessToken":"valid-google-access-token"}), 403),
        (json!({"accessToken":"old-google-access-token"}), 403),
        (json!({"accessToken":"timed-google-access-token"}), 202),
        (json!({"idToken":"recent-google-id-token"}), 202),
    ] {
        let login = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/auth/oauth/google")
                .insert_header(("X-Fiestaaa-Auth-Response", "bearer"))
                .set_json(payload)
                .to_request(),
        )
        .await;
        assert_eq!(login.status(), 200);
        let body: Value = test::read_body_json(login).await;
        let id = body["public_id"].as_str().unwrap();
        assert_eq!(account.get_or_insert_with(|| id.to_owned()), id);
        let request = link_call(
            LINK_REQUEST,
            body["token"].as_str().unwrap(),
            json!({"public_id":id}),
        )
        .to_request();
        let response = test::call_service(&app, request).await;
        assert_eq!(response.status().as_u16(), expected);
        if expected == 403 {
            let error: Value = test::read_body_json(response).await;
            assert_eq!(error["error"], "recent_login_required");
            assert!(server.mailbox.lock().unwrap().is_none());
        } else {
            assert!(server.mailbox.lock().unwrap().take().is_some());
            sqlx::query(
                "UPDATE password_link_challenges SET requested_at=NOW()-INTERVAL '2 minutes'",
            )
            .execute(&pool)
            .await?;
        }
    }
    server.stop().await;
    Ok(())
}
