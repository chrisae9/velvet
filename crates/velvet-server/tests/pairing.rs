//! Linking a new device from a signed-in one. The messages are opaque here;
//! `velvet_core::linking` makes them.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::TestServer;
use serde_json::{Value, json};
use velvet_server::mail::MemoryMailer;
use velvet_server::{Config, ManualClock, SignupMode, VelvetServer};

const PASSWORD: &str = "correct horse";

struct Answer {
    status: u16,
    body: Value,
    retry_after: Option<String>,
}

impl Answer {
    fn error(&self) -> &str {
        self.body["error"].as_str().unwrap_or("")
    }
    fn text(&self, key: &str) -> String {
        self.body[key].as_str().unwrap().to_string()
    }
}

async fn post(server: &TestServer, path: &str, token: Option<&str>, body: Value) -> Answer {
    let mut req = reqwest::Client::new()
        .post(format!("{}/account/api/{path}", server.base))
        .header("Content-Type", "application/json")
        .body(body.to_string());
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let resp = req.send().await.unwrap();
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap().to_string());
    let bytes = resp.bytes().await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Answer {
        status,
        body,
        retry_after,
    }
}

async fn get(server: &TestServer, path: &str, token: &str) -> Answer {
    let resp = reqwest::Client::new()
        .get(format!("{}/account/api/{path}", server.base))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let body = serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap_or(Value::Null);
    Answer {
        status,
        body,
        retry_after: None,
    }
}

async fn start() -> (TestServer, Arc<ManualClock>, String) {
    start_with(|_| {}).await
}

async fn start_with(tweak: impl FnOnce(&mut Config)) -> (TestServer, Arc<ManualClock>, String) {
    let clock = Arc::new(ManualClock::default());
    let c = clock.clone();
    let server = TestServer::start_with(
        |cfg: &mut Config| {
            cfg.signup = SignupMode::Open;
            tweak(cfg);
        },
        move |cfg| VelvetServer::with_mailer(cfg, Arc::new(MemoryMailer::default()), c).unwrap(),
    )
    .await;
    let up = post(
        &server,
        "signup",
        None,
        json!({ "email": "ana@example.com", "password": PASSWORD, "device_name": "phone" }),
    )
    .await;
    assert_eq!(up.status, 201, "{}", up.body);
    let token = up.text("token");
    (server, clock, token)
}

async fn start_pairing(server: &TestServer, old: &str) -> String {
    let made = post(server, "pair", Some(old), json!({})).await;
    assert_eq!(made.status, 201, "{}", made.body);
    assert!(made.body["expires_ms"].as_i64().unwrap() > 0);
    made.text("id")
}

/// The new device's wait token.
async fn join(server: &TestServer, id: &str) -> String {
    let joined = post(
        server,
        "pair/join",
        None,
        json!({ "id": id, "message": "hello" }),
    )
    .await;
    assert_eq!(joined.status, 200, "{}", joined.body);
    joined.text("wait_token")
}

async fn wait(server: &TestServer, token: &str) -> Answer {
    post(server, "pair/wait", None, json!({ "wait_token": token })).await
}

async fn status(server: &TestServer, old: &str, id: &str) -> Value {
    let a = post(server, "pair/status", Some(old), json!({ "id": id })).await;
    assert_eq!(a.status, 200, "{}", a.body);
    a.body
}

async fn client_id(server: &TestServer, token: &str) -> String {
    get(server, "me", token).await.text("client_id")
}

async fn approve(server: &TestServer, old: &str, id: &str, message: &str) -> Answer {
    let client = client_id(server, old).await;
    let body =
        json!({ "id": id, "message": message, "device_name": " laptop ", "client_id": client });
    post(server, "pair/approve", Some(old), body).await
}

async fn deny(server: &TestServer, old: &str, id: &str) -> Answer {
    post(server, "pair/deny", Some(old), json!({ "id": id })).await
}

fn state(of: &str) -> Value {
    json!({ "state": of, "message": null })
}

#[tokio::test]
async fn links_a_device_once_the_other_agreed() {
    let (server, _clock, phone) = start().await;
    let id = start_pairing(&server, &phone).await;
    assert_eq!(status(&server, &phone, &id).await, state("open"));
    // Nothing to agree to yet.
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 404);

    let laptop = join(&server, &id).await;
    let joined = status(&server, &phone, &id).await;
    assert_eq!(joined, json!({ "state": "joined", "message": "hello" }));
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "joined" })
    );
    assert_eq!(get(&server, "me", &laptop).await.status, 401);

    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 204);
    assert_eq!(status(&server, &phone, &id).await, state("approved"));
    assert_eq!(get(&server, "me", &laptop).await.status, 401);
    let linked = wait(&server, &laptop).await;
    assert_eq!(
        (linked.text("state"), linked.text("message")),
        ("linked".into(), "answer".into())
    );
    assert_eq!(linked.text("client_id"), client_id(&server, &phone).await);
    assert_eq!(client_id(&server, &laptop).await, linked.text("client_id"));
    assert_eq!(status(&server, &phone, &id).await, state("linked"));

    // Lost answers, on either side: the same again, and still one device.
    assert_eq!(wait(&server, &laptop).await.body, linked.body);
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 204);
    assert_eq!(approve(&server, &phone, &id, "other").await.status, 404);
    let no = deny(&server, &phone, &id).await;
    assert_eq!((no.status, no.error()), (409, "pairing_approved"));
    let sessions = get(&server, "sessions", &phone).await.body;
    let names = sessions.to_string();
    assert_eq!(names.matches("\"laptop\"").count(), 1, "{names}");

    // Signed out, it stays out.
    let out = post(&server, "logout", Some(&laptop), json!({})).await;
    assert_eq!(out.status, 204);
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "expired" })
    );
}

#[tokio::test]
async fn only_the_first_to_join_counts() {
    let (server, _clock, phone) = start().await;
    let id = start_pairing(&server, &phone).await;
    join(&server, &id).await;
    let hello = json!({ "id": id, "message": "me too" });
    let second = post(&server, "pair/join", None, hello).await;
    assert_eq!((second.status, second.error()), (409, "pairing_used"));
    assert_eq!(status(&server, &phone, &id).await["message"], "hello");
    let hello = json!({ "id": "nope", "message": "x" });
    let unknown = post(&server, "pair/join", None, hello).await;
    assert_eq!((unknown.status, unknown.error()), (404, "pairing_gone"));
    for bad in [String::new(), "x".repeat(6000)] {
        let id = start_pairing(&server, &phone).await;
        let bad = post(
            &server,
            "pair/join",
            None,
            json!({ "id": id, "message": bad }),
        )
        .await;
        assert_eq!(bad.status, 400);
    }
}

#[tokio::test]
async fn a_no_is_final() {
    let (server, _clock, phone) = start().await;
    let id = start_pairing(&server, &phone).await;
    let laptop = join(&server, &id).await;
    assert_eq!(deny(&server, &phone, &id).await.status, 204);
    assert_eq!(deny(&server, &phone, &id).await.status, 204);
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "denied" })
    );
    assert_eq!(status(&server, &phone, &id).await, state("denied"));
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 404);
    assert_eq!(get(&server, "me", &laptop).await.status, 401);
}

#[tokio::test]
async fn codes_last_ten_minutes_and_an_approval_two_more() {
    let (server, clock, phone) = start().await;
    let id = start_pairing(&server, &phone).await;
    let laptop = join(&server, &id).await;
    clock.advance(Duration::from_secs(10 * 60 - 1));
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 204);
    clock.advance(Duration::from_secs(2 * 60 - 1));
    assert_eq!(wait(&server, &laptop).await.body["state"], "linked");

    let id = start_pairing(&server, &phone).await;
    let late = join(&server, &id).await;
    clock.advance(Duration::from_secs(10 * 60));
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 404);
    assert_eq!(
        wait(&server, &late).await.body,
        json!({ "state": "expired" })
    );
    assert_eq!(status(&server, &phone, &id).await, state("expired"));
    // The device linked before stays.
    assert_eq!(get(&server, "me", &laptop).await.status, 200);
}

#[tokio::test]
async fn only_the_device_that_shows_the_code_decides() {
    let (server, _clock, phone) = start().await;
    let login =
        json!({ "email": "ana@example.com", "password": PASSWORD, "device_name": "tablet" });
    let tablet = post(&server, "login", None, login).await.text("token");
    let id = start_pairing(&server, &phone).await;
    let laptop = join(&server, &id).await;
    assert_eq!(status(&server, &tablet, &id).await, state("expired"));
    assert_eq!(approve(&server, &tablet, &id, "answer").await.status, 404);
    deny(&server, &tablet, &id).await;
    assert_eq!(status(&server, &phone, &id).await["state"], "joined");

    // Never a token, whatever its scopes.
    let scopes = ["account:read", "devices:write", "tokens:write"];
    let agent = json!({ "name": "agent", "scopes": scopes });
    let agent = post(&server, "tokens", Some(&phone), agent)
        .await
        .text("token");
    for path in ["pair", "pair/status", "pair/approve", "pair/deny"] {
        let no = post(&server, path, Some(&agent), json!({ "id": id })).await;
        assert_eq!((no.status, no.error()), (403, "device_required"), "{path}");
        let no = post(&server, path, None, json!({ "id": id })).await;
        assert_eq!(no.status, 401, "{path}");
    }

    // Signed out, it can't have agreed, even just before.
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 204);
    assert_eq!(
        post(&server, "logout", Some(&phone), json!({}))
            .await
            .status,
        204
    );
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "expired" })
    );
    assert_eq!(get(&server, "me", &laptop).await.status, 401);
}

#[tokio::test]
async fn a_key_replacement_ends_it() {
    let (server, _clock, phone) = start().await;
    let id = start_pairing(&server, &phone).await;
    let laptop = join(&server, &id).await;
    assert_eq!(approve(&server, &phone, &id, "old key").await.status, 204);
    let begun = post(
        &server,
        "rotate/begin",
        Some(&phone),
        json!({ "password": PASSWORD }),
    )
    .await;
    assert_eq!(begun.status, 200, "{}", begun.body);
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "key_changed" })
    );
    assert_eq!(status(&server, &phone, &id).await, state("key_changed"));
    assert_eq!(get(&server, "me", &laptop).await.status, 401);

    // The key of other data.
    let id = start_pairing(&server, &phone).await;
    let laptop = join(&server, &id).await;
    let body =
        json!({ "id": id, "message": "a", "device_name": "x", "client_id": uuid::Uuid::nil() });
    let no = post(&server, "pair/approve", Some(&phone), body).await;
    assert_eq!((no.status, no.error()), (409, "key_changed"));
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "key_changed" })
    );
}

#[tokio::test]
async fn a_new_code_replaces_the_one_before() {
    let (server, _clock, phone) = start().await;
    let first = start_pairing(&server, &phone).await;
    let laptop = join(&server, &first).await;
    start_pairing(&server, &phone).await;
    assert_eq!(status(&server, &phone, &first).await, state("expired"));
    assert_eq!(
        wait(&server, &laptop).await.body,
        json!({ "state": "expired" })
    );
}

#[tokio::test]
async fn a_disabled_account_links_nothing() {
    let (server, _clock, phone) = start().await;
    let id = start_pairing(&server, &phone).await;
    let laptop = join(&server, &id).await;
    assert_eq!(approve(&server, &phone, &id, "answer").await.status, 204);
    let account = server.db.account_by_email("ana@example.com").await.unwrap();
    let account = account.unwrap().id;
    assert!(server.db.set_disabled(account, true).await.unwrap());
    let off = wait(&server, &laptop).await;
    assert_eq!((off.status, off.error()), (403, "account_disabled"));
}

#[tokio::test]
async fn joining_is_limited_per_address() {
    let (server, _clock, phone) = start_with(|c| c.limits.rate_pair_per_min = 3).await;
    let id = start_pairing(&server, &phone).await;
    let guess = json!({ "id": "guess", "message": "x" });
    for _ in 0..3 {
        assert_eq!(
            post(&server, "pair/join", None, guess.clone()).await.status,
            404
        );
    }
    let limited = post(
        &server,
        "pair/join",
        None,
        json!({ "id": id, "message": "x" }),
    )
    .await;
    assert_eq!((limited.status, limited.error()), (429, "rate_limited"));
    assert_eq!(limited.retry_after.as_deref(), Some("60"));
}
