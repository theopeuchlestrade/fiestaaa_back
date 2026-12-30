use super::*;
use actix_web::{http::Method, web};
use fiestaaa_back::{rate_limit::AuthRateLimiter, state::AppState};
use serde_json::{Value, json};

const OWNER: &str = "organizer@example.invalid";
const OTHER: &str = "other@example.invalid";
const PREVIEW: &str = "/group/preview";
const ANSWER: &str = "/group/respond";
const CORRECT: &str = "/group/correct";
const SECRET: &str = "synthetic group link tests";

struct Fixture {
    event: i64,
    owner: String,
    other: String,
    link: String,
    list: String,
    date: String,
}

impl Fixture {
    async fn seed(pool: &PgPool) -> sqlx::Result<Self> {
        reset_tables(pool, &["users"]).await?;
        let event = seed_event(pool, OWNER).await?;
        seed_event(pool, OTHER).await?;
        let date = sqlx::query_scalar(
            "SELECT to_char(date_event,'YYYY-MM-DD') FROM events WHERE event_id=$1",
        )
        .bind(event)
        .fetch_one(pool)
        .await?;
        Ok(Self {
            event,
            owner: admin_token(SECRET, OWNER).unwrap(),
            other: admin_token(SECRET, OTHER).unwrap(),
            link: format!("/events/{event}/group-link"),
            list: format!("/events/{event}/group-responses"),
            date,
        })
    }
    fn settings(&self, capacity: i32) -> Value {
        json!({"label":"Picnic","date":self.date,"capacity":capacity,"ttl_hours":48})
    }
    fn review(&self, receipt: &Value) -> String {
        format!(
            "{}/{}/review",
            self.list,
            receipt["response_id"].as_str().unwrap()
        )
    }
}

fn enabled(pool: &PgPool, attempts: usize) -> web::Data<AppState> {
    let mut state = build_state(pool.clone(), SECRET, &[]).into_inner();
    let config = std::sync::Arc::get_mut(&mut state).unwrap();
    config.group_links_enabled = true;
    config.invitation_rate_limiter =
        AuthRateLimiter::new(attempts, std::time::Duration::from_secs(60), None);
    web::Data::from(state)
}
fn call(method: Method, path: &str, token: &str, body: Value) -> test::TestRequest {
    let mut req = test::TestRequest::default().method(method).uri(path);
    if !token.is_empty() {
        req = req.insert_header(("Authorization", format!("Bearer {token}")));
    }
    if !body.is_null() {
        req = req.set_json(body);
    }
    req
}
fn answer(link: &Value, name: &str, attending: bool) -> Value {
    json!({"token":link["token"],"request_id":Uuid::new_v4(),"name":name,"attending":attending})
}
fn correction(link: &Value, receipt: &Value, name: &str, attending: bool) -> Value {
    json!({"token":link["token"],"response_id":receipt["response_id"],"correction_token":receipt["correction_token"],"name":name,"attending":attending})
}

macro_rules! check {
    ($app:expr,$method:ident,$path:expr,$token:expr,$body:expr,$expected:expr) => {{
        let res = test::call_service(
            &$app,
            call(Method::$method, $path, $token, $body).to_request(),
        )
        .await;
        assert_eq!(res.status().as_u16(), $expected);
        assert_eq!(
            res.headers().get("Cache-Control").unwrap(),
            "private, no-store"
        );
        assert_eq!(
            res.headers().get("X-Robots-Tag").unwrap(),
            "noindex, nofollow, noarchive"
        );
        if res.status().is_success() && res.status() != StatusCode::NO_CONTENT {
            test::read_body_json::<Value, _>(res).await
        } else {
            Value::Null
        }
    }};
}

#[tokio::test]
async fn guest_capabilities_are_private_independent_and_never_grant_membership()
-> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    let f = Fixture::seed(&pool).await?;
    let app = test::init_service(
        App::new()
            .app_data(enabled(&pool, 100))
            .configure(routes::configure),
    )
    .await;
    check!(app, GET, &f.link, &f.owner, Value::Null, 404);
    check!(app, POST, &f.link, "", f.settings(2), 401);
    check!(app, POST, &f.link, &f.other, f.settings(2), 404);
    check!(app, POST, &f.link, &f.owner, f.settings(0), 400);
    let mut changed = f.settings(1);
    changed["date"] = json!("2001-01-01");
    check!(app, POST, &f.link, &f.owner, changed, 409);
    let link = check!(app, POST, &f.link, &f.owner, f.settings(2), 201);
    let body = json!({"token":link["token"]});
    for path in [PREVIEW, ANSWER, CORRECT] {
        check!(app, GET, path, "", body.clone(), 405);
    }
    for _ in 0..2 {
        let preview = check!(app, POST, PREVIEW, "", body.clone(), 200);
        assert!(preview == json!({"label":"Picnic","date":f.date}));
    }
    assert!(
        check!(app, GET, &f.list, &f.owner, Value::Null, 200)
            .as_array()
            .unwrap()
            .is_empty()
    );
    check!(app, POST, ANSWER, "", answer(&link, "  ", true), 400);
    let mut invalid_id = answer(&link, "Valid name", true);
    invalid_id["request_id"] = json!(Uuid::nil());
    check!(app, POST, ANSWER, "", invalid_id, 400);
    check!(
        app,
        POST,
        ANSWER,
        "",
        json!({"token":link["token"],"unexpected":true}),
        400
    );
    let a = answer(&link, "Alex", true);
    let first = check!(app, POST, ANSWER, "", a.clone(), 201);
    let retry = check!(app, POST, ANSWER, "", a.clone(), 200);
    assert!(first == retry);
    let mut changed = a.clone();
    changed["name"] = json!("Wrong");
    check!(app, POST, ANSWER, "", changed, 409);
    let second = check!(app, POST, ANSWER, "", answer(&link, "Alex", false), 201);
    assert!(first["response_id"] != second["response_id"]);
    let mut stolen = correction(&link, &first, "Impostor", true);
    stolen["response_id"] = second["response_id"].clone();
    check!(app, POST, CORRECT, "", stolen, 410);
    let update = correction(&link, &second, "Lee", true);
    check!(app, POST, CORRECT, "", update.clone(), 204);
    check!(app, POST, CORRECT, "", update, 204);
    check!(
        app,
        POST,
        CORRECT,
        "",
        correction(&link, &second, "Lee", false),
        409
    );
    check!(app, POST, &f.link, &f.owner, f.settings(1), 409);
    check!(app, GET, &f.list, &f.other, Value::Null, 404);
    check!(app, DELETE, &f.link, &f.other, Value::Null, 404);
    let confirm = json!({"decision":"confirmed"});
    check!(app, POST, &f.review(&first), &f.other, confirm.clone(), 404);
    for _ in 0..2 {
        check!(app, POST, &f.review(&first), &f.owner, confirm.clone(), 204);
    }
    check!(
        app,
        POST,
        &f.review(&first),
        &f.owner,
        json!({"decision":"dismissed"}),
        409
    );
    check!(
        app,
        POST,
        CORRECT,
        "",
        correction(&link, &first, "Alex", false),
        410
    );
    let list = check!(app, GET, &f.list, &f.owner, Value::Null, 200);
    let replies = list.as_array().unwrap();
    assert_eq!(replies.len(), 2);
    assert!(
        replies
            .iter()
            .all(|r| r.as_object().unwrap().len() == 4 && r["attending"] == true)
    );
    assert!(
        replies
            .iter()
            .any(|r| r["name"] == "Alex" && r["decision"] == "confirmed")
    );
    assert!(
        replies
            .iter()
            .any(|r| r["name"] == "Lee" && r["decision"] == "pending")
    );
    for token in [&link["token"], &first["correction_token"]] {
        for suffix in ["", "/expenses", "/invitations", "/polls"] {
            let req = call(
                Method::GET,
                &format!("/events/{}{suffix}", f.event),
                token.as_str().unwrap(),
                Value::Null,
            )
            .to_request();
            assert_eq!(test::call_service(&app, req).await.status(), 401);
        }
        let vote = call(
            Method::POST,
            &format!("/events/{}/polls/1/vote", f.event),
            token.as_str().unwrap(),
            json!({"option_ids":[1]}),
        )
        .to_request();
        assert_eq!(test::call_service(&app, vote).await.status(), 401);
    }
    let claim = call(Method::POST, "/share/claim", &f.other, body).to_request();
    assert_eq!(test::call_service(&app, claim).await.status(), 404);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM invitations")
            .fetch_one(&pool)
            .await?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn last_place_is_atomic_and_dismissal_or_decline_releases_it() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    let f = Fixture::seed(&pool).await?;
    let app = test::init_service(
        App::new()
            .app_data(enabled(&pool, 100))
            .configure(routes::configure),
    )
    .await;
    let link = check!(app, POST, &f.link, &f.owner, f.settings(1), 201);
    let submit = |name| call(Method::POST, ANSWER, "", answer(&link, name, true)).to_request();
    let (a, b) = tokio::join!(
        test::call_service(&app, submit("A")),
        test::call_service(&app, submit("B"))
    );
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [201, 409]);
    let first: Value = test::read_body_json(if a.status() == 201 { a } else { b }).await;
    let declined = check!(app, POST, ANSWER, "", answer(&link, "C", false), 201);
    let update = correction(&link, &declined, "C", true);
    check!(app, POST, CORRECT, "", update.clone(), 409);
    check!(
        app,
        POST,
        CORRECT,
        "",
        correction(&link, &first, "A", false),
        204
    );
    check!(app, POST, CORRECT, "", update, 204);
    check!(app, POST, ANSWER, "", answer(&link, "D", true), 409);
    check!(
        app,
        POST,
        &f.review(&declined),
        &f.owner,
        json!({"decision":"dismissed"}),
        204
    );
    let d = answer(&link, "D", true);
    let retry = || call(Method::POST, ANSWER, "", d.clone()).to_request();
    let (a, b) = tokio::join!(
        test::call_service(&app, retry()),
        test::call_service(&app, retry())
    );
    let mut statuses = [a.status().as_u16(), b.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 201]);
    let a: Value = test::read_body_json(a).await;
    let b: Value = test::read_body_json(b).await;
    assert!(a == b);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM event_group_responses WHERE attending AND decision<>'dismissed'"
        )
        .fetch_one(&pool)
        .await?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn rotation_expiry_deadline_revocation_and_deletion_invalidate_public_access()
-> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    let f = Fixture::seed(&pool).await?;
    let app = test::init_service(
        App::new()
            .app_data(enabled(&pool, 100))
            .configure(routes::configure),
    )
    .await;
    let first = check!(app, POST, &f.link, &f.owner, f.settings(1), 201);
    let reply = check!(app, POST, ANSWER, "", answer(&first, "Alex", true), 201);
    check!(app, GET, &f.link, &f.other, Value::Null, 404);
    let status = check!(app, GET, &f.link, &f.owner, Value::Null, 200);
    assert!(
        status
            == json!({"label":"Picnic","date":f.date,"active":true,"capacity":1,"occupied":1,"expires_at":first["expires_at"]})
    );
    let rotated = check!(app, POST, &f.link, &f.owner, f.settings(1), 201);
    assert!(rotated["token"] != first["token"]);
    check!(app, POST, PREVIEW, "", json!({"token":first["token"]}), 410);
    check!(app, POST, ANSWER, "", answer(&first, "Visitor", false), 410);
    check!(
        app,
        POST,
        CORRECT,
        "",
        correction(&rotated, &reply, "Alex", false),
        410
    );
    check!(
        app,
        POST,
        ANSWER,
        "",
        answer(&rotated, "Visitor", true),
        409
    );
    for _ in 0..2 {
        check!(app, DELETE, &f.link, &f.owner, Value::Null, 204);
    }
    check!(
        app,
        POST,
        ANSWER,
        "",
        answer(&rotated, "Visitor", false),
        410
    );
    let expiring = check!(app, POST, &f.link, &f.owner, f.settings(2), 201);
    sqlx::query("UPDATE event_group_links SET expires_at=now()-INTERVAL '1 minute'")
        .execute(&pool)
        .await?;
    check!(
        app,
        POST,
        ANSWER,
        "",
        answer(&expiring, "Visitor", true),
        410
    );
    let live = check!(app, POST, &f.link, &f.owner, f.settings(2), 201);
    sqlx::query("UPDATE users SET suspended=true WHERE id=(SELECT owner_user_id FROM events WHERE event_id=$1)").bind(f.event).execute(&pool).await?;
    check!(app, POST, PREVIEW, "", json!({"token":live["token"]}), 410);
    check!(app, POST, ANSWER, "", answer(&live, "Visitor", true), 410);
    sqlx::query("UPDATE users SET suspended=false")
        .execute(&pool)
        .await?;

    sqlx::query("UPDATE events SET invitation_deadline=CURRENT_DATE-2 WHERE event_id=$1")
        .bind(f.event)
        .execute(&pool)
        .await?;
    check!(app, POST, ANSWER, "", answer(&live, "Visitor", true), 410);
    check!(app, POST, &f.link, &f.owner, f.settings(2), 409);
    check!(
        app,
        POST,
        &f.review(&reply),
        &f.owner,
        json!({"decision":"confirmed"}),
        409
    );
    sqlx::query("UPDATE events SET invitation_deadline=NULL,deleted_at=NOW(),purge_at=NOW()+INTERVAL '1 day',deletion_reason='owner' WHERE event_id=$1").bind(f.event).execute(&pool).await?;
    check!(app, GET, &f.list, &f.owner, Value::Null, 404);
    check!(app, POST, &f.link, &f.owner, f.settings(2), 404);
    check!(app, POST, PREVIEW, "", json!({"token":live["token"]}), 410);
    sqlx::query(
        "UPDATE events SET deleted_at=NULL,purge_at=NULL,deletion_reason=NULL WHERE event_id=$1",
    )
    .bind(f.event)
    .execute(&pool)
    .await?;
    check!(app, POST, ANSWER, "", answer(&live, "Visitor", true), 410);
    let next = check!(app, POST, &f.link, &f.owner, f.settings(2), 201);
    sqlx::query("UPDATE events SET date_event=CURRENT_DATE-3 WHERE event_id=$1")
        .bind(f.event)
        .execute(&pool)
        .await?;
    check!(app, POST, PREVIEW, "", json!({"token":next["token"]}), 410);
    check!(app, POST, &f.link, &f.owner, f.settings(2), 409);
    sqlx::query("DELETE FROM events WHERE event_id=$1")
        .bind(f.event)
        .execute(&pool)
        .await?;
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT (SELECT count(*) FROM event_group_responses)+(SELECT count(*) FROM event_group_links)").fetch_one(&pool).await?,0);
    Ok(())
}

#[tokio::test]
async fn rate_limits_and_rollback_leave_personal_claims_single_use() -> Result<(), Box<dyn Error>> {
    let Some(pool) = obtain_pool().await else {
        return Ok(());
    };
    let _guard = DB_LOCK.lock().await;
    let f = Fixture::seed(&pool).await?;
    let app = test::init_service(
        App::new()
            .app_data(enabled(&pool, 1))
            .configure(routes::configure),
    )
    .await;
    let link = check!(app, POST, &f.link, &f.owner, f.settings(2), 201);
    let reply = check!(app, POST, ANSWER, "", answer(&link, "One", true), 201);
    check!(app, POST, ANSWER, "", answer(&link, "Two", true), 429);
    let off = test::init_service(
        App::new()
            .app_data(build_state(pool.clone(), SECRET, &[]))
            .configure(routes::configure),
    )
    .await;
    check!(off, POST, &f.link, &f.owner, f.settings(2), 404);
    assert_eq!(
        check!(off, GET, &f.link, &f.owner, Value::Null, 200)["active"],
        false
    );
    check!(off, POST, ANSWER, "", answer(&link, "Three", true), 410);
    check!(
        off,
        POST,
        CORRECT,
        "",
        correction(&link, &reply, "One", false),
        410
    );
    check!(off, POST, PREVIEW, "", json!({"token":link["token"]}), 410);
    assert_eq!(
        check!(off, GET, &f.list, &f.owner, Value::Null, 200)
            .as_array()
            .unwrap()
            .len(),
        1
    );
    check!(off, DELETE, &f.link, &f.owner, Value::Null, 204);
    let personal = call(
        Method::POST,
        &format!("/events/{}/share", f.event),
        &f.owner,
        Value::Null,
    );
    let response = test::call_service(&off, personal.to_request()).await;
    assert_eq!(response.status(), 201);
    let body: Value = test::read_body_json(response).await;
    for status in [200, 410] {
        let claim = call(
            Method::POST,
            "/share/claim",
            &f.other,
            json!({"token":body["token"]}),
        )
        .to_request();
        assert_eq!(
            test::call_service(&off, claim).await.status().as_u16(),
            status
        );
    }
    Ok(())
}
