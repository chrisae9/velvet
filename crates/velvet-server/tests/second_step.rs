//! Two-step sign-in: authenticator apps, passkeys and recovery codes; turning it on and off, signing in with it, and what it
//! must not give away.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{TestServer, now_ms};
use ring::digest::{SHA256, digest};
use ring::hmac;
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use serde_json::{Value, json};
use velvet_server::mail::MemoryMailer;
use velvet_server::{Clock, DB_FILE, ManualClock, VelvetServer};

const EMAIL: &str = "ana@example.com";
const PASSWORD: &str = "correct horse";
const ORIGIN: &str = "https://tasks.example.com";
const HOST: &str = "tasks.example.com";
const STEP: Duration = Duration::from_secs(30);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct Setup {
    server: TestServer,
    mailer: Arc<MemoryMailer>,
    clock: Arc<ManualClock>,
    /// A signed-in device's.
    token: String,
}

/// A server with one confirmed account.
async fn setup() -> Setup {
    let mailer = Arc::new(MemoryMailer::default());
    let clock = Arc::new(ManualClock::default());
    let (m, c) = (mailer.clone(), clock.clone());
    let server = TestServer::start_with(
        |cfg| {
            cfg.signup = velvet_server::SignupMode::Open;
            cfg.web_url = ORIGIN.into();
            cfg.smtp_url = Some("smtp://localhost:2525".into());
            cfg.smtp_from = Some("Velvet <velvet@example.com>".into());
            cfg.limits.rate_login_per_min = 1000;
            cfg.limits.rate_login_ip_per_min = 1000;
        },
        move |cfg| VelvetServer::with_mailer(cfg, m, c).unwrap(),
    )
    .await;
    let mut s = Setup {
        server,
        mailer,
        clock,
        token: String::new(),
    };
    let body = json!({ "email": EMAIL, "password": PASSWORD, "device_name": "phone" });
    let (status, body) = s.call("POST", "signup", None, body).await;
    assert_eq!(status, 201);
    s.token = body["token"].as_str().unwrap().to_string();
    let id = s.account().await;
    s.server.db.set_verified(id, true).await.unwrap();
    s
}

impl Setup {
    async fn account(&self) -> i64 {
        let account = self.server.db.account_by_email(EMAIL).await.unwrap();
        account.unwrap().id
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> (u16, Value) {
        let url = format!("{}/account/api/{path}", self.server.base);
        let mut req = reqwest::Client::new().request(method.parse().unwrap(), url);
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        let resp = req.body(body.to_string()).send().await.unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A call from the signed-in device.
    async fn device(&self, path: &str, body: Value) -> (u16, Value) {
        self.call("POST", path, Some(&self.token), body).await
    }

    async fn status(&self) -> Value {
        let (status, body) = self
            .call("GET", "second-step", Some(&self.token), Value::Null)
            .await;
        assert_eq!(status, 200);
        body
    }

    /// Signs in: the status, and the error code if refused.
    async fn login(&self, password: &str, code: Option<&str>) -> (u16, String) {
        let mut body = json!({ "email": EMAIL, "password": password, "device_name": "laptop" });
        if let Some(code) = code {
            body["code"] = json!(code);
        }
        let (status, body) = self.call("POST", "login", None, body).await;
        assert_eq!(status == 200, body["token"].is_string());
        (status, body["error"].as_str().unwrap_or("").to_string())
    }

    /// The code an app with `secret` shows now.
    fn code(&self, secret: &str) -> String {
        let bytes = unbase32(secret);
        let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &bytes);
        let step = self.clock.now_ms() / 30_000;
        let tag = hmac::sign(&key, &step.to_be_bytes());
        let tag = tag.as_ref();
        let at = usize::from(tag[19] & 0xf);
        let n = u32::from_be_bytes(tag[at..at + 4].try_into().unwrap()) & 0x7fff_ffff;
        format!("{:06}", n % 1_000_000)
    }

    /// A code that is wrong for a while.
    fn wrong(&self, secret: &str) -> String {
        let right: u32 = self.code(secret).parse().unwrap();
        format!("{:06}", (right + 500_000) % 1_000_000)
    }

    async fn propose(&self) -> String {
        let (status, body) = self
            .device("second-step/app", json!({ "password": PASSWORD }))
            .await;
        assert_eq!(status, 200, "{body}");
        let secret = body["secret"].as_str().unwrap().to_string();
        assert!(body["uri"].as_str().unwrap().contains(&secret));
        secret
    }

    async fn confirm(&self, code: &str) -> (u16, Value) {
        self.device("second-step/app/confirm", json!({ "code": code }))
            .await
    }

    /// Turns it on: the app's secret and the recovery codes. The code it used
    /// has passed.
    async fn turn_on(&self) -> (String, Vec<String>) {
        let secret = self.propose().await;
        let (status, body) = self.confirm(&self.code(&secret)).await;
        assert_eq!(status, 200, "{body}");
        let codes = recovery(&body);
        self.clock.advance(STEP);
        (secret, codes)
    }

    /// The subjects mailed so far, once there are `n` (the signup's first).
    async fn subjects(&self, n: usize) -> Vec<String> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.mailer.sent().len() < n && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // One too many would come right after.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sent = self.mailer.sent();
        assert_eq!(sent.len(), n, "{sent:?}");
        assert!(sent.iter().all(|m| m.to == EMAIL));
        sent.into_iter().map(|m| m.subject).collect()
    }
}

/// What `GET second-step` answers without passkeys.
fn shown(app: bool, recovery_codes: u32) -> Value {
    json!({ "app": app, "passkeys": [], "recovery_codes": recovery_codes, "rp_id": HOST })
}

fn unbase32(s: &str) -> Vec<u8> {
    let (mut out, mut bits, mut n) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes() {
        let v = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            .iter()
            .position(|&x| x == c);
        n = n << 5 | v.unwrap() as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
            n &= (1 << bits) - 1;
        }
    }
    out
}

fn recovery(body: &Value) -> Vec<String> {
    let codes: Vec<String> = serde_json::from_value(body["recovery_codes"].clone()).unwrap();
    assert_eq!(codes.len(), 10);
    codes
}

fn refused(code: &str) -> (u16, String) {
    (401, code.to_string())
}

fn ok() -> (u16, String) {
    (200, String::new())
}

#[tokio::test]
async fn it_is_off_until_a_code_proves_that_an_app_has_the_secret() {
    let s = setup().await;
    assert_eq!(s.status().await, shown(false, 0));
    let (status, body) = s
        .device("second-step/app", json!({ "password": "wrong horse" }))
        .await;
    assert_eq!((status, &body["error"]), (401, &json!("wrong_password")));
    // Nothing to confirm yet.
    assert_eq!(s.confirm("123456").await.1["error"], "setup_expired");

    let secret = s.propose().await;
    assert_eq!(unbase32(&secret).len(), 20);
    assert_eq!(s.confirm(&s.wrong(&secret)).await.1["error"], "wrong_code");
    // Still off: signing in takes the password alone.
    assert_eq!(s.status().await["app"], false);
    assert_eq!(s.login(PASSWORD, None).await, ok());

    let (status, body) = s.confirm(&s.code(&secret)).await;
    assert_eq!(status, 200);
    recovery(&body);
    assert_eq!(s.status().await, shown(true, 10));
    let me = s.call("GET", "me", Some(&s.token), Value::Null).await.1;
    assert_eq!(me["second_step"], true);
    assert_eq!(
        s.subjects(2).await[1],
        "Two-step sign-in changed for Velvet"
    );
}

#[tokio::test]
async fn a_setup_expires() {
    let s = setup().await;
    let secret = s.propose().await;
    s.clock.advance(15 * 2 * STEP);
    assert_eq!(
        s.confirm(&s.code(&secret)).await.1["error"],
        "setup_expired"
    );
    assert_eq!(s.status().await["app"], false);
}

#[tokio::test]
async fn signing_in_takes_a_code_and_each_works_once() {
    let s = setup().await;
    let (secret, _) = s.turn_on().await;
    assert_eq!(
        s.login(PASSWORD, None).await,
        refused("second_step_required")
    );
    assert_eq!(
        s.login(PASSWORD, Some(" ")).await,
        refused("second_step_required")
    );
    assert_eq!(
        s.login(PASSWORD, Some(&s.wrong(&secret))).await,
        refused("wrong_code")
    );
    let code = s.code(&secret);
    assert_eq!(s.login(PASSWORD, Some(&code)).await, ok());
    assert_eq!(s.login(PASSWORD, Some(&code)).await, refused("wrong_code"));
    s.clock.advance(STEP);
    let code = s.code(&secret);
    let spaced = format!("{} {}", &code[..3], &code[3..]);
    assert_eq!(s.login(PASSWORD, Some(&spaced)).await, ok());
}

#[tokio::test]
async fn the_code_that_turned_it_on_is_used_up() {
    let s = setup().await;
    let secret = s.propose().await;
    let code = s.code(&secret);
    assert_eq!(s.confirm(&code).await.0, 200);
    assert_eq!(s.login(PASSWORD, Some(&code)).await, refused("wrong_code"));
}

#[tokio::test]
async fn a_wrong_password_never_tells_that_there_is_a_second_step() {
    let s = setup().await;
    let (secret, codes) = s.turn_on().await;
    for code in [None, Some(s.code(&secret)), Some(codes[0].clone())] {
        assert_eq!(
            s.login("wrong horse", code.as_deref()).await,
            refused("wrong_credentials")
        );
    }
    // Neither code was used up.
    assert_eq!(s.status().await["recovery_codes"], 10);
    assert_eq!(s.login(PASSWORD, Some(&s.code(&secret))).await, ok());
}

#[tokio::test]
async fn a_recovery_code_works_once_and_mails_the_owner() {
    let s = setup().await;
    let (_, codes) = s.turn_on().await;
    s.subjects(2).await;
    let sloppy = codes[3].replace('-', " ").to_uppercase();
    assert_eq!(s.login(PASSWORD, Some(&sloppy)).await, ok());
    assert_eq!(
        s.login(PASSWORD, Some(&codes[3])).await,
        refused("wrong_code")
    );
    assert_eq!(s.status().await["recovery_codes"], 9);
    assert_eq!(s.subjects(3).await[2], "A Velvet recovery code was used");

    // New ones replace the old.
    let (status, body) = s
        .device(
            "second-step/recovery-codes",
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(status, 200);
    let new = recovery(&body);
    assert_eq!(
        s.login(PASSWORD, Some(&codes[0])).await,
        refused("wrong_code")
    );
    assert_eq!(s.login(PASSWORD, Some(&new[0])).await, ok());
}

#[tokio::test]
async fn moving_to_another_app_keeps_the_recovery_codes() {
    let s = setup().await;
    let (old, codes) = s.turn_on().await;
    let new = s.propose().await;
    // The old one counts until the new one is confirmed.
    assert_eq!(s.login(PASSWORD, Some(&s.code(&old))).await, ok());
    let (status, body) = s.confirm(&s.code(&new)).await;
    assert_eq!((status, body), (200, json!({ "recovery_codes": null })));
    s.clock.advance(STEP);
    assert_eq!(
        s.login(PASSWORD, Some(&s.code(&old))).await,
        refused("wrong_code")
    );
    assert_eq!(s.login(PASSWORD, Some(&s.code(&new))).await, ok());
    assert_eq!(s.login(PASSWORD, Some(&codes[0])).await, ok());
}

#[tokio::test]
async fn guessing_app_codes_stops_and_the_owner_hears_of_it() {
    let s = setup().await;
    let (secret, codes) = s.turn_on().await;
    s.subjects(2).await;
    // Right codes don't count.
    for _ in 0..3 {
        assert_eq!(s.login(PASSWORD, Some(&s.code(&secret))).await, ok());
        s.clock.advance(STEP);
    }
    for _ in 0..20 {
        assert_eq!(
            s.login(PASSWORD, Some(&s.wrong(&secret))).await,
            refused("wrong_code")
        );
    }
    // Now not even the right one, but a recovery code still is.
    let (status, error) = s.login(PASSWORD, Some(&s.code(&secret))).await;
    assert_eq!((status, error.as_str()), (429, "too_many_codes"));
    assert_eq!(s.login(PASSWORD, Some(&codes[0])).await, ok());
    let subjects = s.subjects(4).await;
    assert_eq!(subjects[2], "Someone may have your Velvet password");
    assert_eq!(subjects[3], "A Velvet recovery code was used");
}

#[tokio::test]
async fn a_password_reset_leaves_it_on() {
    let s = setup().await;
    let (secret, _) = s.turn_on().await;
    let now = now_ms() + 60 * 60 * 1000;
    let (_, link) = s
        .server
        .db
        .create_email_token(
            s.account().await,
            velvet_server::accounts::db::EmailPurpose::Reset,
            now + DAY.as_millis() as i64,
            now,
        )
        .await
        .unwrap();
    let body = json!({ "token": link, "new_password": "battery staple" });
    assert_eq!(s.call("POST", "reset/confirm", None, body).await.0, 204);
    assert_eq!(
        s.login("battery staple", None).await,
        refused("second_step_required")
    );
    assert_eq!(
        s.login("battery staple", Some(&s.code(&secret))).await,
        ok()
    );
}

#[tokio::test]
async fn a_signed_in_device_and_the_password_turn_it_off() {
    let s = setup().await;
    let (_, codes) = s.turn_on().await;
    let (status, body) = s
        .device("second-step/off", json!({ "password": "wrong horse" }))
        .await;
    assert_eq!((status, &body["error"]), (401, &json!("wrong_password")));
    for _ in 0..2 {
        let (status, _) = s
            .device("second-step/off", json!({ "password": PASSWORD }))
            .await;
        assert_eq!(status, 204);
    }
    assert_eq!(s.status().await, shown(false, 0));
    assert_eq!(s.login(PASSWORD, None).await, ok());
    let (status, body) = s
        .device(
            "second-step/recovery-codes",
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("second_step_off")));
    // Said once, however often it is turned off.
    assert_eq!(s.subjects(3).await[2], "Two-step sign-in is off for Velvet");
    // Turned on again, the old recovery codes stay dead.
    s.turn_on().await;
    assert_eq!(
        s.login(PASSWORD, Some(&codes[0])).await,
        refused("wrong_code")
    );
}

#[tokio::test]
async fn agent_tokens_cant_touch_it() {
    let s = setup().await;
    let body =
        json!({ "name": "agent", "scopes": ["account:read", "devices:write", "tokens:write"] });
    let (status, made) = s.device("tokens", body).await;
    assert_eq!(status, 201);
    let token = made["token"].as_str();
    for (method, path) in [
        ("GET", "second-step"),
        ("POST", "second-step/app"),
        ("POST", "second-step/app/confirm"),
        ("POST", "second-step/recovery-codes"),
        ("POST", "second-step/off"),
        ("POST", "second-step/passkeys"),
        ("POST", "second-step/passkeys/confirm"),
        ("POST", "second-step/passkeys/remove"),
    ] {
        let body = json!({ "password": PASSWORD, "code": "123456" });
        let (status, body) = s.call(method, path, token, body.clone()).await;
        assert_eq!(
            (status, &body["error"]),
            (403, &json!("device_required")),
            "{path}"
        );
        assert_eq!(s.call(method, path, None, json!({})).await.0, 401, "{path}");
    }
}

#[tokio::test]
async fn the_operator_can_turn_it_off() {
    let dir = tempfile::tempdir().unwrap();
    let server = TestServer::start_in(dir.path(), |_| {}).await;
    let account = server.account(uuid::Uuid::new_v4()).await;
    let conn = rusqlite::Connection::open(dir.path().join(DB_FILE)).unwrap();
    conn.execute(
        "INSERT INTO second_step (account_id, secret) VALUES (?1, x'00')",
        [account.id],
    )
    .unwrap();
    let run = || {
        let mut cfg = velvet_server::Config::new(dir.path().to_path_buf());
        cfg.web_url = common::WEB_URL.to_string();
        let args = ["second-step-off".to_string(), account.email.clone()];
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            velvet_server::admin::run(&args, &cfg, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        })
    };
    let email = &account.email;
    assert_eq!(
        run().await.unwrap(),
        format!("Turned two-step sign-in off for {email}.\n")
    );
    assert_eq!(
        run().await.unwrap(),
        format!("Two-step sign-in is already off for {email}.\n")
    );
}

// Passkeys.

fn b64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = c
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..=c.len() {
            out.push(char::from(A[(n >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

/// A passkey in software, with what it says about where it was used.
struct Key {
    pair: EcdsaKeyPair,
    id: Vec<u8>,
    host: &'static str,
    origin: &'static str,
    flags: u8,
}

impl Key {
    fn new(id: u8) -> Key {
        let (alg, rng) = (&ECDSA_P256_SHA256_ASN1_SIGNING, SystemRandom::new());
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng).unwrap();
        Key {
            pair: EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref(), &rng).unwrap(),
            id: vec![id; 16],
            host: HOST,
            origin: ORIGIN,
            flags: 1,
        }
    }

    fn data(&self, flags: u8) -> Vec<u8> {
        let mut data = digest(&SHA256, self.host.as_bytes()).as_ref().to_vec();
        data.push(flags);
        data.extend([0; 4]);
        data
    }

    fn client_data(&self, kind: &str, challenge: &str) -> Vec<u8> {
        json!({ "type": kind, "challenge": challenge, "origin": self.origin, "crossOrigin": false })
            .to_string()
            .into_bytes()
    }

    fn created(&self, challenge: &str) -> Value {
        let mut data = self.data(self.flags | 0x40);
        data.extend([0; 16]);
        data.extend((self.id.len() as u16).to_be_bytes());
        data.extend(&self.id);
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend(self.pair.public_key().as_ref());
        json!({
            "name": "Laptop",
            "id": b64(&self.id),
            "client_data": b64(&self.client_data("webauthn.create", challenge)),
            "authenticator_data": b64(&data),
            "public_key": b64(&spki),
        })
    }

    fn answer(&self, challenge: &str) -> Value {
        let data = self.data(self.flags);
        let client_data = self.client_data("webauthn.get", challenge);
        let mut message = data.clone();
        message.extend(digest(&SHA256, &client_data).as_ref());
        let sig = self.pair.sign(&SystemRandom::new(), &message).unwrap();
        json!({
            "id": b64(&self.id),
            "client_data": b64(&client_data),
            "authenticator_data": b64(&data),
            "signature": b64(sig.as_ref()),
        })
    }
}

impl Setup {
    async fn add_challenge(&self) -> String {
        let (status, body) = self
            .device("second-step/passkeys", json!({ "password": PASSWORD }))
            .await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["rp_id"], HOST);
        body["challenge"].as_str().unwrap().to_string()
    }

    async fn add(&self, body: Value) -> (u16, Value) {
        self.device("second-step/passkeys/confirm", body).await
    }

    /// Adds `key`; the recovery codes, if it turned two-step sign-in on.
    async fn add_key(&self, key: &Key) -> Value {
        let challenge = self.add_challenge().await;
        let (status, body) = self.add(key.created(&challenge)).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    async fn options(&self, password: &str) -> (u16, Value) {
        let body = json!({ "email": EMAIL, "password": password });
        self.call("POST", "login/second-step", None, body).await
    }

    async fn sign_in_challenge(&self) -> String {
        let (status, body) = self.options(PASSWORD).await;
        assert_eq!(status, 200, "{body}");
        body["passkey"]["challenge"].as_str().unwrap().to_string()
    }

    async fn login_with(&self, password: &str, passkey: Value) -> (u16, String) {
        let body = json!({ "email": EMAIL, "password": password, "device_name": "laptop", "passkey": passkey });
        let (status, body) = self.call("POST", "login", None, body).await;
        assert_eq!(status == 200, body["token"].is_string());
        (status, body["error"].as_str().unwrap_or("").to_string())
    }
}

#[tokio::test]
async fn a_passkey_signs_in_after_the_password() {
    let s = setup().await;
    let key = Key::new(7);
    let codes = recovery(&s.add_key(&key).await);
    let now = s.status().await;
    assert_eq!(
        (&now["app"], &now["recovery_codes"]),
        (&json!(false), &json!(10))
    );
    assert_eq!(now["passkeys"][0]["id"], b64(&key.id));
    assert_eq!(now["passkeys"][0]["name"], "Laptop");
    assert_eq!(
        s.subjects(2).await[1],
        "Two-step sign-in changed for Velvet"
    );
    let me = s.call("GET", "me", Some(&s.token), Value::Null).await.1;
    assert_eq!(me["second_step"], true);

    assert_eq!(
        s.login(PASSWORD, None).await,
        refused("second_step_required")
    );
    let (_, options) = s.options(PASSWORD).await;
    assert_eq!(options["app"], false);
    assert_eq!(options["passkey"]["rp_id"], HOST);
    assert_eq!(options["passkey"]["credentials"], json!([b64(&key.id)]));
    let answer = key.answer(options["passkey"]["challenge"].as_str().unwrap());
    // With the wrong password it says nothing, and isn't used up.
    assert_eq!(
        s.login_with("wrong horse", answer.clone()).await,
        refused("wrong_credentials")
    );
    assert_eq!(s.login_with(PASSWORD, answer.clone()).await, ok());
    assert_eq!(
        s.login_with(PASSWORD, answer).await,
        refused("wrong_passkey")
    );
    // No app: its codes are no good, the recovery codes are.
    assert_eq!(
        s.login(PASSWORD, Some("123456")).await,
        refused("wrong_code")
    );
    assert_eq!(s.login(PASSWORD, Some(&codes[0])).await, ok());
}

#[tokio::test]
async fn an_answer_counts_only_from_the_right_key_place_and_time() {
    let s = setup().await;
    let mut key = Key::new(7);
    s.add_key(&key).await;
    let bad = refused("wrong_passkey");

    // Another key under this one's id, and one the account doesn't have.
    let c = s.sign_in_challenge().await;
    assert_eq!(s.login_with(PASSWORD, Key::new(7).answer(&c)).await, bad);
    let c = s.sign_in_challenge().await;
    assert_eq!(s.login_with(PASSWORD, Key::new(8).answer(&c)).await, bad);
    // Another site, by either of the two names it has; nobody there.
    key.origin = "https://tasks.example.com.evil.example";
    let c = s.sign_in_challenge().await;
    assert_eq!(s.login_with(PASSWORD, key.answer(&c)).await, bad);
    (key.origin, key.host) = (ORIGIN, "example.com");
    let c = s.sign_in_challenge().await;
    assert_eq!(s.login_with(PASSWORD, key.answer(&c)).await, bad);
    (key.host, key.flags) = (HOST, 0);
    let c = s.sign_in_challenge().await;
    assert_eq!(s.login_with(PASSWORD, key.answer(&c)).await, bad);
    key.flags = 1;
    // A challenge for adding one, a made-up one, a changed answer, a late one.
    let c = s.add_challenge().await;
    assert_eq!(s.login_with(PASSWORD, key.answer(&c)).await, bad);
    assert_eq!(s.login_with(PASSWORD, key.answer("AAAA")).await, bad);
    let c = s.sign_in_challenge().await;
    let mut changed = key.answer(&c);
    changed["authenticator_data"] = json!(b64(&key.data(5)));
    assert_eq!(s.login_with(PASSWORD, changed).await, bad);
    let c = s.sign_in_challenge().await;
    s.clock.advance(Duration::from_secs(5 * 60));
    assert_eq!(s.login_with(PASSWORD, key.answer(&c)).await, bad);

    let c = s.sign_in_challenge().await;
    assert_eq!(s.login_with(PASSWORD, key.answer(&c)).await, ok());
    let subjects = s.subjects(3).await;
    assert_eq!(subjects[2], "Someone may have your Velvet password");
}

#[tokio::test]
async fn a_new_passkey_is_checked() {
    let s = setup().await;
    let (status, body) = s
        .device("second-step/passkeys", json!({ "password": "wrong horse" }))
        .await;
    assert_eq!((status, &body["error"]), (401, &json!("wrong_password")));
    let mut key = Key::new(7);
    let c = s.add_challenge().await;
    let good = key.created(&c);
    for (field, value) in [
        ("id", json!(b64(&[9; 16]))),
        ("public_key", json!(b64(b"not a key"))),
        ("authenticator_data", json!(b64(&key.data(1)))),
        (
            "client_data",
            json!(b64(&key.client_data("webauthn.get", &c))),
        ),
    ] {
        let mut body = good.clone();
        body[field] = value;
        let (status, body) = s.add(body).await;
        assert_eq!(
            (status, &body["error"]),
            (400, &json!("passkey_refused")),
            "{field}"
        );
    }
    key.origin = "https://evil.example";
    assert_eq!(s.add(key.created(&c)).await.1["error"], "passkey_refused");
    assert_eq!(s.status().await, status_off());
    assert_eq!(s.add(good.clone()).await.0, 200);
    // Once only, and not the same one again.
    assert_eq!(s.add(good).await.1["error"], "setup_expired");
    key.origin = ORIGIN;
    let c = s.add_challenge().await;
    assert_eq!(s.add(key.created(&c)).await.1["error"], "passkey_refused");
}

fn status_off() -> Value {
    shown(false, 0)
}

#[tokio::test]
async fn apps_and_passkeys_share_the_recovery_codes_and_the_last_to_go_turns_it_off() {
    let s = setup().await;
    let (_, codes) = s.turn_on().await;
    let (one, two) = (Key::new(1), Key::new(2));
    assert_eq!(s.add_key(&one).await["recovery_codes"], Value::Null);
    assert_eq!(s.add_key(&two).await["recovery_codes"], Value::Null);
    assert_eq!(s.login(PASSWORD, Some(&codes[0])).await, ok());
    let (_, options) = s.options(PASSWORD).await;
    assert_eq!(options["app"], true);
    assert_eq!(
        options["passkey"]["credentials"].as_array().unwrap().len(),
        2
    );

    let remove = |key: &Key, password: &str| json!({ "password": password, "id": b64(&key.id) });
    let path = "second-step/passkeys/remove";
    assert_eq!(s.device(path, remove(&one, "wrong horse")).await.0, 401);
    let c = s.sign_in_challenge().await;
    assert_eq!(s.device(path, remove(&one, PASSWORD)).await.0, 204);
    assert_eq!(s.device(path, remove(&one, PASSWORD)).await.0, 404);
    assert_eq!(
        s.login_with(PASSWORD, one.answer(&c)).await,
        refused("wrong_passkey")
    );
    // Off forgets all of it.
    assert_eq!(
        s.device("second-step/off", json!({ "password": PASSWORD }))
            .await
            .0,
        204
    );
    assert_eq!(s.status().await, status_off());
    assert_eq!(s.login(PASSWORD, None).await, ok());

    // With passkeys alone, an app is one more; the last passkey turns it off.
    recovery(&s.add_key(&two).await);
    assert_eq!(s.device(path, remove(&two, PASSWORD)).await.0, 204);
    assert_eq!(s.status().await, status_off());
    recovery(&s.add_key(&two).await);
    let secret = s.propose().await;
    assert_eq!(
        s.confirm(&s.code(&secret)).await.1,
        json!({ "recovery_codes": null })
    );
    assert_eq!(s.device(path, remove(&two, PASSWORD)).await.0, 204);
    let now = s.status().await;
    assert_eq!(
        (&now["app"], &now["recovery_codes"]),
        (&json!(true), &json!(10))
    );
}

#[tokio::test]
async fn the_options_need_the_password() {
    let s = setup().await;
    s.add_key(&Key::new(7)).await;
    let (status, body) = s.options("wrong horse").await;
    assert_eq!((status, &body["error"]), (401, &json!("wrong_credentials")));
    let body = json!({ "email": "nobody@example.com", "password": PASSWORD });
    let (status, body) = s.call("POST", "login/second-step", None, body).await;
    assert_eq!((status, &body["error"]), (401, &json!("wrong_credentials")));
    // Another account's challenge is no good here.
    let body = json!({ "email": "bo@example.com", "password": PASSWORD, "device_name": "x" });
    let bo = s.call("POST", "signup", None, body).await.1["token"].clone();
    let account = s
        .server
        .db
        .account_by_email("bo@example.com")
        .await
        .unwrap();
    s.server
        .db
        .set_verified(account.unwrap().id, true)
        .await
        .unwrap();
    let body = json!({ "password": PASSWORD });
    let path = "second-step/passkeys";
    let theirs = s.call("POST", path, bo.as_str(), body).await.1;
    let c = theirs["challenge"].as_str().unwrap();
    assert_eq!(
        s.add(Key::new(9).created(c)).await.1["error"],
        "setup_expired"
    );
}
