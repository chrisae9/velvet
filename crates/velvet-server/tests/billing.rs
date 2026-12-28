//! Billing, against a fake Stripe.

mod common;

use std::collections::HashMap;
use std::path::Path as FsPath;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use common::{TestServer, WEB_URL, now_ms, serve};
use ring::hmac;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;
use velvet_server::accounts::db::{Account, SessionKind};
use velvet_server::accounts::scopes::Scopes;
use velvet_server::mail::MemoryMailer;
use velvet_server::{Config, ManualClock, SignupMode, StripeConfig, VelvetServer};

const PASSWORD: &str = "correct horse";
const SECRET: &str = "whsec_test";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What the fake Stripe holds, and the calls it got.
#[derive(Default)]
struct Fake {
    subscriptions: Vec<Value>,
    /// Paid invoices: amount and time in seconds.
    invoices: Vec<(i64, i64)>,
    open_pages: Vec<String>,
    calls: Vec<(String, HashMap<String, String>)>,
    /// Answer every call with this status.
    down: Option<u16>,
    /// Refuse to cancel subscriptions.
    keeps: bool,
}

type Stripe = Arc<Mutex<Fake>>;

async fn fake(State(stripe): State<Stripe>, req: Request) -> (StatusCode, String) {
    let (parts, body) = req.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let mut s = stripe.lock().unwrap();
    let is = |name: &str, value: &str| parts.headers[name] == value;
    assert!(is("authorization", "Bearer rk_test") && parts.headers.contains_key("stripe-version"));
    let form = match parts.method {
        Method::GET => parts.uri.query().unwrap_or("").to_string(),
        _ => String::from_utf8(body.to_vec()).unwrap(),
    };
    let form: HashMap<String, String> = reqwest::Url::parse(&format!("http://x/?{form}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    let path = parts.uri.path().trim_start_matches("/v1/").to_string();
    let call = format!("{} {path}", parts.method);
    s.calls.push((call.clone(), form));
    if let Some(status) = s.down {
        let status = StatusCode::from_u16(status).unwrap();
        return (
            status,
            json!({ "error": { "type": "api_error" } }).to_string(),
        );
    }
    let answer = match call.as_str() {
        "POST customers" => json!({ "id": "cus_1" }),
        "GET subscriptions" => json!({ "data": s.subscriptions }),
        "GET invoices" => {
            let invoice = |(paid, at): &(i64, i64)| json!({ "amount_paid": paid, "status_transitions": { "paid_at": at } });
            json!({ "data": s.invoices.iter().map(invoice).collect::<Vec<_>>() })
        }
        "GET checkout/sessions" => {
            json!({ "data": s.open_pages.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>() })
        }
        "POST checkout/sessions" => {
            let id = format!("cs_{}", s.calls.len());
            s.open_pages.push(id.clone());
            json!({ "id": id, "url": "https://checkout.test/page" })
        }
        "POST billing_portal/sessions" => json!({ "url": "https://portal.test/page" }),
        _ if path.ends_with("/expire") => {
            s.open_pages.clear();
            json!({ "id": "cs" })
        }
        _ if parts.method == Method::DELETE => {
            if s.keeps {
                let error = json!({ "error": { "type": "invalid_request_error" } });
                return (StatusCode::BAD_REQUEST, error.to_string());
            }
            let id = path.trim_start_matches("subscriptions/");
            let sub = s.subscriptions.iter_mut().find(|x| x["id"] == id);
            let sub = sub.expect("a known subscription");
            sub["status"] = json!("canceled");
            sub.clone()
        }
        other => panic!("unexpected call {other}"),
    };
    (StatusCode::OK, answer.to_string())
}

fn subscription(status: &str, until_ms: i64) -> Value {
    json!({
        "id": "sub_1", "status": status, "created": 1, "discounts": [],
        "cancel_at": null, "cancel_at_period_end": false, "ended_at": null,
        "trial_start": null, "trial_end": null,
        "cancellation_details": { "reason": null },
        "items": { "data": [{
            "current_period_start": until_ms / 1000 - 86_400,
            "current_period_end": until_ms / 1000,
            "price": { "recurring": { "interval": "month" } },
        }] },
    })
}

struct Billed {
    server: TestServer,
    stripe: Stripe,
    clock: Arc<ManualClock>,
    mailer: Arc<MemoryMailer>,
    dir: TempDir,
    api: String,
}

fn settings(api: &str) -> impl FnOnce(&mut Config) + use<> {
    let api = api.to_string();
    move |cfg| {
        cfg.signup = SignupMode::Open;
        cfg.smtp_url = Some("smtp://localhost:2525".into());
        cfg.smtp_from = Some("Velvet <velvet@example.com>".into());
        cfg.stripe = Some(StripeConfig {
            key: "rk_test".into(),
            webhook_secret: SECRET.into(),
            price_month: "price_month".into(),
            price_year: "price_year".into(),
            trial_days: 14,
            free_coupon: Some("free1".into()),
            refund_days: 14,
            support_email: "help@example.com".into(),
            refund_policy_url: Some("https://example.com/refunds".into()),
            api,
        });
    }
}

async fn billed() -> Billed {
    let stripe = Stripe::default();
    let addr = serve(Router::new().fallback(fake).with_state(stripe.clone())).await;
    let api = format!("http://{addr}");
    let clock = Arc::new(ManualClock::default());
    let dir = TempDir::new().unwrap();
    let mailer = Arc::new(MemoryMailer::default());
    let (c, m) = (clock.clone(), mailer.clone());
    let build = move |cfg| VelvetServer::with_mailer(cfg, m, c).unwrap();
    let server = TestServer::start_built(dir.path(), settings(&api), build).await;
    Billed {
        server,
        stripe,
        clock,
        mailer,
        dir,
        api,
    }
}

impl Billed {
    /// A signed-up account with a confirmed address, and a device's token.
    async fn account(&self) -> (Account, String) {
        let email = format!("{}@example.com", Uuid::new_v4());
        let body = json!({ "email": email, "password": PASSWORD, "device_name": "phone" });
        let (status, made) = call(&self.server, "POST", "signup", None, body).await;
        assert_eq!(status, 201, "{made}");
        let account = self
            .server
            .db
            .account_by_email(&email)
            .await
            .unwrap()
            .unwrap();
        self.server.db.set_verified(account.id, true).await.unwrap();
        (account, made["token"].as_str().unwrap().to_string())
    }

    /// An account that went through checkout and has `sub`.
    async fn subscribed(&self, sub: Value) -> (Account, String) {
        let (account, token) = self.account().await;
        let (status, _) = self.checkout(&token, "month").await;
        assert_eq!(status, 200);
        self.set(vec![sub]);
        assert_eq!(self.event("invoice", "cus_1").await, 200);
        (account, token)
    }

    async fn checkout(&self, token: &str, interval: &str) -> (u16, Value) {
        let body = json!({ "interval": interval });
        call(&self.server, "POST", "billing/checkout", Some(token), body).await
    }

    async fn me(&self, token: &str) -> Value {
        call(&self.server, "GET", "me", Some(token), Value::Null)
            .await
            .1["billing"]
            .clone()
    }

    fn set(&self, subscriptions: Vec<Value>) {
        self.stripe.lock().unwrap().subscriptions = subscriptions;
    }

    fn down(&self, status: Option<u16>) {
        self.stripe.lock().unwrap().down = status;
    }

    /// The calls since the last time.
    fn calls(&self) -> Vec<(String, HashMap<String, String>)> {
        std::mem::take(&mut self.stripe.lock().unwrap().calls)
    }

    /// Stripe's webhook about `customer`; its status.
    async fn event(&self, object: &str, customer: &str) -> u16 {
        // The content claims a paid subscription; nothing may believe it.
        let body = json!({ "type": "any", "data": { "object": {
            "object": object, "customer": customer, "status": "active",
        } } })
        .to_string();
        let signature = sign(&body, SECRET);
        self.webhook(body, &signature).await
    }

    async fn webhook(&self, body: String, signature: &str) -> u16 {
        reqwest::Client::new()
            .post(format!("{}/billing/webhook", self.server.base))
            .header("Stripe-Signature", signature)
            .body(body)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

fn sign(body: &str, secret: &str) -> String {
    let t = now_ms() / 1000;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, format!("{t}.{body}").as_bytes());
    let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("t={t},v1={hex}")
}

async fn call(
    server: &TestServer,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let url = format!("{}/account/api/{path}", server.base);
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

async fn admin(dir: &FsPath, api: &str, args: &[&str]) -> Result<String, String> {
    let mut cfg = Config::new(dir.to_path_buf());
    cfg.web_url = WEB_URL.to_string();
    settings(api)(&mut cfg);
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        velvet_server::admin::run(&args, &cfg, &mut out).map(|()| String::from_utf8(out).unwrap())
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn checkout_makes_one_customer_and_one_open_page() {
    let b = billed().await;
    let (account, token) = b.account().await;
    let (status, body) = b.checkout(&token, "month").await;
    assert_eq!(
        (status, &body["url"]),
        (200, &json!("https://checkout.test/page"))
    );
    let calls = b.calls();
    assert_eq!(calls[0].0, "POST customers");
    assert_eq!(calls[0].1["email"], account.email);
    assert_eq!(
        calls[0].1["metadata[velvet_account]"],
        account.uid.to_string()
    );
    let page = &calls[1].1;
    for (k, v) in [
        ("mode", "subscription"),
        ("managed_payments[enabled]", "true"),
        ("customer", "cus_1"),
        ("line_items[0][price]", "price_month"),
        ("success_url", "http://web.test/#/billing/done"),
        ("cancel_url", "http://web.test/#/billing/cancelled"),
        ("payment_method_collection", "always"),
        ("subscription_data[trial_period_days]", "14"),
        (
            "subscription_data[trial_settings][end_behavior][missing_payment_method]",
            "cancel",
        ),
    ] {
        assert_eq!(page[k], v, "{k}");
    }

    // Again, for a year: the same customer, and the first page is closed.
    assert_eq!(b.checkout(&token, "year").await.0, 200);
    let calls = b.calls();
    let names: Vec<&str> = calls.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(names[0], "GET checkout/sessions");
    assert!(names[1].ends_with("/expire"), "{names:?}");
    assert_eq!(names[2..], ["GET subscriptions", "POST checkout/sessions"]);
    assert_eq!(calls[3].1["line_items[0][price]"], "price_year");
}

#[tokio::test]
async fn a_second_subscription_is_refused_and_a_trial_is_given_once() {
    let b = billed().await;
    let (_, token) = b.account().await;
    b.checkout(&token, "month").await;
    // Paid a moment ago; no webhook has come yet.
    for status in ["trialing", "active", "past_due", "unpaid", "paused"] {
        let mut sub = subscription(status, now_ms());
        sub["trial_start"] = json!(1);
        b.set(vec![sub]);
        let (code, body) = b.checkout(&token, "month").await;
        assert_eq!(
            (code, &body["error"]),
            (409, &json!("already_subscribed")),
            "{status}"
        );
    }
    let mut ended = subscription("canceled", now_ms());
    ended["ended_at"] = json!(now_ms() / 1000);
    b.set(vec![ended]);
    b.calls();
    assert_eq!(b.checkout(&token, "month").await.0, 200);
    let page = b.calls().pop().unwrap().1;
    assert!(!page.contains_key("subscription_data[trial_period_days]"));
}

#[tokio::test]
async fn two_checkouts_at_once_leave_one_page_open() {
    let b = billed().await;
    let (_, token) = b.account().await;
    let (one, two) = tokio::join!(b.checkout(&token, "month"), b.checkout(&token, "year"));
    assert_eq!((one.0, two.0), (200, 200));
    assert_eq!(b.stripe.lock().unwrap().open_pages.len(), 1);
    let made = b.calls().iter().filter(|c| c.0 == "POST customers").count();
    assert_eq!(made, 1);
}

#[tokio::test]
async fn who_may_open_the_pages() {
    let b = billed().await;
    let (account, token) = b.account().await;
    let (status, body) = call(&b.server, "POST", "billing/portal", Some(&token), json!({})).await;
    assert_eq!((status, &body["error"]), (409, &json!("no_subscription")));
    let (_, agent) = b
        .server
        .db
        .create_session(
            account.id,
            SessionKind::Token,
            "agent",
            Scopes::ALL,
            None,
            now_ms(),
        )
        .await
        .unwrap();
    for (token, wanted) in [(None, 401), (Some(agent.as_str()), 403)] {
        for path in ["billing/checkout", "billing/portal"] {
            let body = json!({ "interval": "month" });
            assert_eq!(call(&b.server, "POST", path, token, body).await.0, wanted);
        }
    }
    b.server.db.set_verified(account.id, false).await.unwrap();
    assert_eq!(
        b.checkout(&token, "month").await.1["error"],
        "email_unconfirmed"
    );
    b.server.db.set_verified(account.id, true).await.unwrap();
    assert_eq!(b.checkout(&token, "week").await.0, 400);
    assert!(b.calls().is_empty());

    b.checkout(&token, "month").await;
    let (status, body) = call(&b.server, "POST", "billing/portal", Some(&token), json!({})).await;
    assert_eq!(
        (status, &body["url"]),
        (200, &json!("https://portal.test/page"))
    );
}

#[tokio::test]
async fn a_webhook_only_makes_the_server_ask() {
    let b = billed().await;
    let (_, token) = b.account().await;
    b.checkout(&token, "month").await;
    assert_eq!(b.me(&token).await["status"], "none");
    b.calls();

    // The event says active; Stripe itself has no subscription.
    assert_eq!(b.event("customer.subscription", "cus_1").await, 200);
    assert_eq!(b.me(&token).await["status"], "none");
    let asked = b.calls();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1["customer"], "cus_1");
    assert_eq!(asked[0].1["status"], "all");

    let until = now_ms() / 1000 * 1000 + 5_000;
    b.set(vec![subscription("active", until)]);
    assert_eq!(b.event("invoice", "cus_1").await, 200);
    let me = b.me(&token).await;
    assert_eq!(
        me,
        json!({ "status": "active", "interval": "month", "free": false, "ends": false,
                "paid_until": until, "trial_used": false,
                "delete_warning": "This also cancels your subscription now.",
                "refund_policy": "https://example.com/refunds" })
    );
    // Someone else's customer, or no customer at all.
    b.calls();
    assert_eq!(b.event("invoice", "cus_other").await, 200);
    assert_eq!(b.event("invoice", "").await, 200);
    assert!(b.calls().is_empty());
}

#[tokio::test]
async fn an_unsigned_webhook_is_refused() {
    let b = billed().await;
    let (_, token) = b.account().await;
    b.checkout(&token, "month").await;
    b.calls();
    let body = json!({ "data": { "object": { "customer": "cus_1" } } }).to_string();
    for signature in [
        String::new(),
        sign(&body, "whsec_other"),
        sign("{}", SECRET),
    ] {
        assert_eq!(b.webhook(body.clone(), &signature).await, 400);
    }
    // One that was sent ten minutes ago.
    let old = sign(&body, SECRET);
    b.clock.advance(Duration::from_secs(600));
    assert_eq!(b.webhook(body, &old).await, 400);
    assert!(b.calls().is_empty());
}

#[tokio::test]
async fn without_an_answer_the_last_one_stays() {
    let b = billed().await;
    let until = now_ms() / 1000 * 1000;
    let (_, token) = b.subscribed(subscription("active", until)).await;
    b.set(vec![subscription("canceled", until)]);
    for down in [401, 429, 500] {
        b.down(Some(down));
        // Stripe sends it again after a 500.
        assert_eq!(b.event("invoice", "cus_1").await, 500);
        assert_eq!(b.me(&token).await["status"], "active");
        let (status, body) = b.checkout(&token, "month").await;
        assert_eq!(
            (status, &body["error"]),
            (502, &json!("billing_unavailable"))
        );
    }
    b.down(None);
    assert_eq!(b.event("invoice", "cus_1").await, 200);
    assert_eq!(b.me(&token).await["status"], "canceled");
}

#[tokio::test]
async fn a_lost_webhook_is_made_up_for_within_a_day() {
    let b = billed().await;
    let (_, token) = b.subscribed(subscription("active", now_ms())).await;
    b.set(vec![subscription("past_due", now_ms())]);
    b.calls();
    b.server.service.sweep().await;
    assert!(b.calls().is_empty(), "asked about it just now");
    b.clock.advance(DAY + Duration::from_secs(1));
    b.down(Some(500));
    b.server.service.sweep().await;
    assert_eq!(b.me(&token).await["status"], "active");
    // The next hour's sweep tries again.
    b.down(None);
    b.server.service.sweep().await;
    assert_eq!(b.me(&token).await["status"], "past_due");
}

#[tokio::test]
async fn deleting_an_account_ends_its_subscriptions_first() {
    let b = billed().await;
    // Another account's delete changes nothing at Stripe.
    let (_, other) = b.account().await;
    let body = json!({ "password": PASSWORD });
    let deleted = call(&b.server, "POST", "delete", Some(&other), body.clone()).await;
    assert_eq!(deleted.0, 204);
    assert!(b.calls().is_empty());

    let (account, token) = b.subscribed(subscription("active", now_ms())).await;
    let mut second = subscription("incomplete", now_ms());
    second["id"] = json!("sub_2");
    let mut ended = subscription("canceled", now_ms());
    ended["id"] = json!("sub_3");
    b.set(vec![subscription("active", now_ms()), second, ended]);
    b.stripe.lock().unwrap().open_pages.push("cs_left".into());
    b.calls();
    let wrong = json!({ "password": "wrong password" });
    assert_eq!(
        call(&b.server, "POST", "delete", Some(&token), wrong)
            .await
            .0,
        401
    );
    assert!(b.calls().is_empty());

    assert_eq!(
        call(&b.server, "POST", "delete", Some(&token), body)
            .await
            .0,
        204
    );
    assert!(
        b.server
            .db
            .account_by_id(account.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(b.stripe.lock().unwrap().open_pages.is_empty());
    let calls = b.calls();
    let cancelled: Vec<&str> = calls
        .iter()
        .filter_map(|c| c.0.strip_prefix("DELETE "))
        .collect();
    assert_eq!(cancelled, ["subscriptions/sub_1", "subscriptions/sub_2"]);
    // Stripe's news of it, for an account that is gone.
    assert_eq!(b.event("subscription", "cus_1").await, 200);
}

#[tokio::test]
async fn nothing_is_deleted_until_stripe_has_cancelled() {
    let b = billed().await;
    let (account, token) = b.subscribed(subscription("active", now_ms())).await;
    let delete = || async {
        let body = json!({ "password": PASSWORD });
        call(&b.server, "POST", "delete", Some(&token), body).await
    };
    b.down(Some(500));
    let (status, body) = delete().await;
    assert_eq!(
        (status, &body["error"]),
        (502, &json!("billing_unavailable"))
    );
    b.down(None);
    // Stripe refuses the cancel and the subscription goes on.
    b.stripe.lock().unwrap().keeps = true;
    assert_eq!(delete().await.0, 502);
    let yes = ["delete", account.email.as_str(), "--yes"];
    assert!(admin(b.dir.path(), &b.api, &yes).await.is_err());
    assert!(
        b.server
            .db
            .account_by_id(account.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(b.me(&token).await["status"], "active");
    b.stripe.lock().unwrap().keeps = false;

    let asked = admin(b.dir.path(), &b.api, &yes[..2]).await.unwrap_err();
    assert!(asked.contains("and cancels its subscription"), "{asked}");
    admin(b.dir.path(), &b.api, &yes).await.unwrap();
    assert!(
        b.server
            .db
            .account_by_id(account.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        b.stripe.lock().unwrap().subscriptions[0]["status"],
        "canceled"
    );
}

#[tokio::test]
async fn the_warning_and_the_email_say_the_same_about_refunds() {
    // Days since the first payment; the warning; the email.
    for (days, warning, mail) in [
        (
            None,
            "ends your free trial. You won't be charged.",
            "Your free trial has ended",
        ),
        (
            Some(3),
            "To get your first payment back, email help@example.com by",
            "You can still get your first payment back",
        ),
        (
            Some(20),
            "The time left isn't refunded.",
            "The 14 days to ask for a refund ended on",
        ),
    ] {
        let b = billed().await;
        let now = now_ms() / 1000;
        // The trial's own invoice is of nothing.
        let mut invoices = vec![(0, now - 40 * 86_400)];
        invoices.extend(days.map(|d| (299, now - d * 86_400)));
        b.stripe.lock().unwrap().invoices = invoices;
        let status = if days.is_some() { "active" } else { "trialing" };
        let (account, token) = b.subscribed(subscription(status, now_ms())).await;
        let shown = b.me(&token).await["delete_warning"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(shown.contains(warning), "{shown}");

        let body = json!({ "password": PASSWORD });
        assert_eq!(
            call(&b.server, "POST", "delete", Some(&token), body)
                .await
                .0,
            204
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        let sent = b.mailer.sent();
        let sent: Vec<_> = sent
            .iter()
            .filter(|m| m.subject.ends_with("is deleted"))
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, account.email);
        assert!(sent[0].body.contains(mail), "{}", sent[0].body);
        assert!(sent[0].body.contains("https://example.com/refunds"));
    }
}

#[tokio::test]
async fn a_free_account_shows_as_free() {
    let b = billed().await;
    let mut free = subscription("active", now_ms());
    free["discounts"] = json!([{ "source": { "type": "coupon", "coupon": "free1" } }]);
    let (_, token) = b.subscribed(free).await;
    let me = b.me(&token).await;
    assert_eq!(
        (&me["free"], &me["delete_warning"]),
        (&json!(true), &Value::Null)
    );
    // Nothing to say about money, so no email.
    let body = json!({ "password": PASSWORD });
    assert_eq!(
        call(&b.server, "POST", "delete", Some(&token), body)
            .await
            .0,
        204
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !b.mailer
            .sent()
            .iter()
            .any(|m| m.subject.ends_with("is deleted"))
    );
}

#[tokio::test]
async fn the_operator_can_ask_again() {
    let b = billed().await;
    let (_, token) = b.subscribed(subscription("active", now_ms())).await;
    b.set(vec![subscription("canceled", now_ms())]);
    let out = admin(b.dir.path(), &b.api, &["billing-refresh"])
        .await
        .unwrap();
    assert_eq!(out, "Asked about 1 account; 0 failed.\n");
    assert_eq!(b.me(&token).await["status"], "canceled");
}

#[tokio::test]
async fn without_billing_nothing_shows() {
    let s = TestServer::start(|cfg| cfg.signup = SignupMode::Open).await;
    let body = json!({ "email": "ana@example.com", "password": PASSWORD, "device_name": "phone" });
    let (_, made) = call(&s, "POST", "signup", None, body).await;
    let token = made["token"].as_str();
    let keys = |v: Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let (_, info) = call(&s, "GET", "info", None, Value::Null).await;
    assert_eq!(
        keys(info),
        [
            "email_confirmation",
            "push",
            "signup",
            "smtp",
            "vapid_public_key",
            "version"
        ]
    );
    let (_, me) = call(&s, "GET", "me", token, Value::Null).await;
    assert_eq!(
        keys(me),
        ["client_id", "email", "email_verified", "key_format", "uid"]
    );
    // As any unknown path.
    let unknown = call(&s, "POST", "nothing", token, json!({})).await;
    for path in ["billing/checkout", "billing/portal"] {
        assert_eq!(call(&s, "POST", path, token, json!({})).await, unknown);
    }
    let hook = reqwest::Client::new().post(format!("{}/billing/webhook", s.base));
    assert_eq!(hook.send().await.unwrap().status(), 404);
    let body = json!({ "password": PASSWORD });
    assert_eq!(call(&s, "POST", "delete", token, body).await.0, 204);
}
