use super::*;
use actix_web::{App, test, web};
use fiestaaa_back::{
    auth::{encode_jwt, session_cookie_name},
    models::Claims,
    notifications::{
        NotificationOutboxWorker, NotificationRequest, notify_users, tokens_by_user_ids,
    },
    observability::render_prometheus,
    routes,
};
const REGISTER: &str = "/me/devices";
const REFRESH: &str = "/me/devices/refresh";
const REVOKE: &str = "/me/devices/revoke";
const SEND: &str = "/v1/projects/fixture-project/messages:send";
const SECRET: &str = "loopback fixtures only";

fn state(pool: &PgPool, service: NotificationService) -> web::Data<fiestaaa_back::state::AppState> {
    let mut inner = common::build_state(pool.clone(), SECRET, &[]).into_inner();
    Arc::get_mut(&mut inner).unwrap().notifications = service;
    web::Data::from(inner)
}
fn session() -> String {
    encode_jwt(
        &Claims {
            session_version: 0,
            sub: "provider@example.invalid".into(),
            handle: "providerqa".into(),
            exp: (now_ts() + 3600) as usize,
        },
        SECRET,
    )
    .unwrap()
}
fn post(path: &str, session: &str, body: Value) -> test::TestRequest {
    test::TestRequest::post()
        .uri(path)
        .insert_header(("Cookie", format!("{}={session}", session_cookie_name())))
        .set_json(body)
}
fn register(token: &str, binding: Uuid) -> Value {
    json!({"platform":"web","kind":"token","token":token,"web_binding":binding})
}
async fn count(pool: &PgPool, id: i64) -> usize {
    tokens_by_user_ids(pool, &[id])
        .await
        .unwrap()
        .get(&id)
        .map_or(0, Vec::len)
}
fn sends(server: &coverage_http::MockServer) -> Vec<Value> {
    server
        .requests()
        .iter()
        .filter(|(path, _)| path == SEND)
        .map(|(_, data)| serde_json::from_slice::<Value>(data).unwrap()["message"].clone())
        .collect()
}
macro_rules! check {
    ($app:expr,$path:expr,$session:expr,$body:expr,$status:expr) => {{
        let res = test::call_service(&$app, post($path, $session, $body).to_request()).await;
        assert_eq!(res.status().as_u16(), $status);
    }};
}

#[actix_web::test]
async fn bound_web_refresh_revocation_expiry_and_logout_are_session_scoped()
-> Result<(), Box<dyn Error>> {
    let Some(pool) = common::obtain_pool().await else {
        return Ok(());
    };
    let _guard = common::DB_LOCK.lock().await;
    common::reset_tables(&pool, &["users"]).await?;
    let id = user(&pool).await;
    let server = coverage_http::MockServer::start();
    let service = loopback_v1(&server)?;
    let off = test::init_service(
        App::new()
            .app_data(state(&pool, service.clone()))
            .configure(routes::configure),
    )
    .await;
    let app = test::init_service(
        App::new()
            .app_data(state(&pool, service.with_web_push_v1(true)))
            .configure(routes::configure),
    )
    .await;
    let a = session();
    let b = session();
    let binding = Uuid::new_v4();
    let other = Uuid::new_v4();
    let first = register("web-one", binding);
    let response = test::call_service(&off, post(REGISTER, &a, first.clone()).to_request()).await;
    assert_eq!(response.status(), 503);
    assert_eq!(
        test::read_body_json::<Value, _>(response).await["error"],
        "web_push_unavailable"
    );
    check!(
        app,
        REGISTER,
        &a,
        json!({"token":"native","platform":"ios","web_binding":binding}),
        400
    );
    check!(app, REGISTER, &a, register("bad", Uuid::nil()), 400);
    check!(app, REGISTER, &a, first.clone(), 200);
    check!(app, REGISTER, &a, first.clone(), 200);
    check!(app, REGISTER, &b, first, 403);
    check!(app, REGISTER, &b, register("web-one", Uuid::new_v4()), 200);
    check!(app, REGISTER, &a, register("web-one", binding), 200);
    check!(
        app,
        REGISTER,
        &a,
        json!({"platform":"web","token":"web-one"}),
        403
    );
    check!(app, REGISTER, &b, register("web-two", other), 200);
    check!(
        off,
        REGISTER,
        &a,
        json!({"token":"native","platform":"android"}),
        200
    );
    assert_eq!(count(&pool, id).await, 3);
    let rotate =
        json!({"old_token":"web-one","new_token":"web-new","kind":"fid","web_binding":binding});
    check!(app, REFRESH, &b, rotate.clone(), 400);
    check!(off, REFRESH, &a, rotate.clone(), 503);
    check!(
        app,
        REFRESH,
        &a,
        json!({"old_token":"web-one","new_token":"web-new","platform":"ios","web_binding":binding}),
        400
    );
    check!(
        app,
        REFRESH,
        &a,
        json!({"old_token":"web-one","new_token":"web-new"}),
        400
    );
    check!(app, REFRESH, &a, rotate, 200);
    assert_eq!(count(&pool, id).await, 3);
    let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM user_devices WHERE web_binding=$1 AND token_kind='fid' AND disabled_at IS NULL)").bind(binding).fetch_one(&pool).await?;
    assert!(valid);
    check!(app, "/auth/logout", &a, json!({}), 200);
    assert_eq!(count(&pool, id).await, 2);
    check!(app, REGISTER, &a, register("web-new", binding), 401);
    check!(off, REVOKE, &b, json!({"token":"web-two"}), 200);
    assert_eq!(count(&pool, id).await, 1);
    check!(app, REGISTER, &b, register("web-two", other), 200);
    sqlx::query("UPDATE user_devices SET web_session_expires_at=NOW()-INTERVAL '1 second' WHERE web_binding=$1").bind(other).execute(&pool).await?;
    assert_eq!(count(&pool, id).await, 1);
    check!(app, REGISTER, &b, register("web-two", other), 200);
    sqlx::query("UPDATE users SET session_version=session_version+1 WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    assert_eq!(count(&pool, id).await, 1);
    server.stop().await;
    Ok(())
}

#[actix_web::test]
async fn mixed_outbox_keeps_native_legacy_and_data_only_web_separate_across_retries()
-> Result<(), Box<dyn Error>> {
    let Some(pool) = common::obtain_pool().await else {
        return Ok(());
    };
    let _guard = common::DB_LOCK.lock().await;
    common::reset_tables(&pool, &["users"]).await?;
    let id = user(&pool).await;
    let server = coverage_http::MockServer::start();
    let service = loopback_v1(&server)?.with_web_push_v1(true);
    let app = test::init_service(
        App::new()
            .app_data(state(&pool, service.clone()))
            .configure(routes::configure),
    )
    .await;
    let auth = session();
    let fixture: Value = serde_json::from_str(include_str!("../fixtures/web-push-v1.json"))?;
    let binding = Uuid::parse_str(fixture["web_binding"].as_str().unwrap())?;
    check!(app, REGISTER, &auth, register("web-target", binding), 200);
    let worker = NotificationOutboxWorker::new(pool.clone(), service.clone());
    let request = || NotificationRequest {
        title: "Private title",
        body: "Private body",
        data: json!({"type":"event_updated","event_id":42,"event_name":"Private fixture","url":"https://unsafe.invalid","shareToken":"private"}),
        dedup_base_key: Some("fixture-outbox"),
        dedup_ttl: Some(600),
    };
    for _ in 0..2 {
        notify_users(&service, &pool, &[id], request()).await;
    }
    let notification_id = Uuid::parse_str(fixture["notification_id"].as_str().unwrap())?;
    let rows = sqlx::query("UPDATE notification_outbox SET notification_id=$1")
        .bind(notification_id)
        .execute(&pool)
        .await?;
    assert_eq!(rows.rows_affected(), 1);
    for (status, error) in [
        (
            400,
            json!({"error":{"details":[{"errorCode":"INVALID_ARGUMENT"}]}}),
        ),
        (404, json!({"error":{"message":"UNREGISTERED"}})),
        (503, json!({"error":{"status":"UNAVAILABLE"}})),
    ] {
        server.response(SEND, status, error);
        worker.process_batch().await?;
        assert_eq!(count(&pool, id).await, 1);
        assert!(sends(&server).last().unwrap() == &json!({"token":"web-target","data":fixture}));
        let rows =
            sqlx::query("UPDATE notification_outbox SET available_at=NOW() WHERE status='retry'")
                .execute(&pool)
                .await?;
        assert_eq!(rows.rows_affected(), 1);
    }
    device(&pool, id, "native").await;
    check!(
        app,
        REGISTER,
        &auth,
        json!({"platform":"web","token":"old-web"}),
        200
    );
    server.response(SEND, 200, json!({"name":"fixture-accepted"}));
    worker.process_batch().await?;
    let all = sends(&server);
    assert_eq!(all.len(), 6);
    assert_eq!(all.iter().filter(|m| m["data"] == fixture).count(), 4);
    for target in ["native", "old-web"] {
        let original = all.iter().find(|m| m["token"] == target).unwrap();
        assert_eq!(original["notification"]["title"], "Private title");
        assert_eq!(original["apns"]["payload"]["aps"]["sound"], "default");
    }
    let record: (String, i32) = sqlx::query_as("SELECT status,attempts FROM notification_outbox")
        .fetch_one(&pool)
        .await?;
    assert_eq!(record, ("sent".into(), 4));
    let expire =
        || sqlx::query("UPDATE notification_outbox SET dedup_expires_at=NOW()-INTERVAL '1 second'");
    expire().execute(&pool).await?;
    notify_users(&service, &pool, &[id], request()).await;
    let next: Uuid = sqlx::query_scalar("SELECT notification_id FROM notification_outbox")
        .fetch_one(&pool)
        .await?;
    assert_ne!(next, notification_id);
    let paused =
        NotificationOutboxWorker::new(pool.clone(), service.clone().with_web_push_v1(false));
    paused.process_batch().await?;
    let all = sends(&server);
    assert_eq!(all.len(), 8);
    assert!(
        all[6..]
            .iter()
            .all(|m| m["token"] != "web-target" && m["notification"].is_object())
    );
    check!(
        app,
        REFRESH,
        &auth,
        json!({"old_token":"web-target","new_token":"web-fid","kind":"fid","web_binding":binding}),
        200
    );
    for target in ["native", "old-web"] {
        check!(app, REVOKE, &auth, json!({"token":target}), 200);
    }
    expire().execute(&pool).await?;
    notify_users(&service, &pool, &[id], request()).await;
    paused.process_batch().await?;
    assert_eq!(sends(&server).len(), 8);
    let status: String = sqlx::query_scalar("SELECT status FROM notification_outbox")
        .fetch_one(&pool)
        .await?;
    assert_eq!(status, "sent");
    expire().execute(&pool).await?;
    notify_users(&service, &pool, &[id], request()).await;
    server.response(SEND, 404, json!({"error":{"details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}));
    worker.process_batch().await?;
    let all = sends(&server);
    let last = all.last().unwrap();
    assert!(
        last["fid"] == "web-fid"
            && last.get("token").is_none()
            && last["data"]["web_binding"] == fixture["web_binding"]
    );
    assert_eq!(count(&pool, id).await, 0);
    let metrics = render_prometheus()?;
    for outcome in [
        "attempt",
        "retry",
        "provider_accepted",
        "provider_rejected",
        "invalid_device",
        "web_paused",
    ] {
        assert!(
            metrics
                .lines()
                .any(|line| line.starts_with("fiestaaa_push_deliveries_total{")
                    && line.contains("platform=\"web\"")
                    && line.contains(&format!("outcome=\"{outcome}\"")))
        );
    }
    for private in [
        "Private title",
        "web-target",
        "private",
        "unsafe.invalid",
        fixture["web_binding"].as_str().unwrap(),
    ] {
        assert!(!metrics.contains(private));
    }
    server.stop().await;
    Ok(())
}
