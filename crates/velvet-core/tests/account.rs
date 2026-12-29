//! The account API client against a real velvet-server (`target/debug/velvet-server`,
//! or `VELVET_SERVER_BIN`). Skipped locally when the binary is missing.
#![cfg(all(not(target_arch = "wasm32"), feature = "native"))]

use std::collections::BTreeSet;
use velvet_core::account::{AccountApi, ReqwestHttp, TokenExpiry};
use velvet_core::engine::{Command, Engine, EngineConfig};
use velvet_core::key::KeyFormat;
use velvet_core::link_device::{Joiner, LinkState, Linker};
use velvet_core::linking::{LinkCode, Linked};
use velvet_core::sync::{ServerUrl, Session};
use velvet_core::test_support::{Account, VelvetServer, spawn_velvet_server};
use velvet_core::{ListKey, NewTask, TaskStatus, VelvetError};

const PASSWORD: &str = "correct horse battery staple";

fn api(server: &VelvetServer) -> AccountApi<ReqwestHttp> {
    let url = ServerUrl::parse(&server.url).unwrap();
    AccountApi::new(url, ReqwestHttp::new().unwrap())
}

fn email() -> String {
    format!("t-{}@example.test", uuid::Uuid::new_v4())
}

/// The `Account` error's status and code, or a panic naming what came back.
fn code<T: std::fmt::Debug>(r: velvet_core::Result<T>) -> (u16, String, String) {
    match r {
        Err(VelvetError::Account {
            status,
            code,
            message,
        }) => (status, code, message),
        other => panic!("expected an account error, got {other:?}"),
    }
}

#[tokio::test]
async fn info_signup_login_me() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let api = api(&server);
    let info = api.info().await.unwrap();
    assert_eq!(info.signup, "open");
    assert!(!info.smtp);
    assert!(!info.email_confirmation);
    assert!(!info.version.is_empty());

    let email = email();
    let up = api
        .signup(&email, PASSWORD, "laptop", None, None)
        .await
        .unwrap();
    assert_eq!(up.key_format, KeyFormat::Raw);
    let me = api.me(&up.session).await.unwrap();
    assert_eq!(me.email, email);
    assert_eq!(me.client_id, up.client_id);
    assert_eq!(me.key_format, 2);

    let in_ = api.login(&email, PASSWORD, "phone", None).await.unwrap();
    assert_eq!(in_.client_id, up.client_id);
    assert_eq!(in_.key_format, KeyFormat::Raw);
    assert_ne!(in_.session, up.session);
    assert_eq!(api.me(&in_.session).await.unwrap().email, email);
}

#[tokio::test]
async fn wrong_password_and_unknown_email_are_the_same_error() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let api = api(&server);
    let email = email();
    api.signup(&email, PASSWORD, "laptop", None, None)
        .await
        .unwrap();
    let wrong = code(api.login(&email, "not the password", "x", None).await);
    let unknown = code(api.login("nobody@example.test", PASSWORD, "x", None).await);
    assert_eq!((wrong.0, wrong.1.as_str()), (401, "wrong_credentials"));
    assert_eq!(wrong, unknown);
}

#[tokio::test]
async fn logout_then_me_is_signed_out() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let api = api(&server);
    api.logout(&account.session).await.unwrap();
    assert_eq!(
        api.me(&account.session).await.unwrap_err(),
        VelvetError::SignedOut
    );
}

#[tokio::test]
async fn tokens_and_scopes() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let api = api(&server);
    let sync_only = api
        .create_token(
            &account.session,
            "agent",
            &["sync".to_string()],
            TokenExpiry::Never,
        )
        .await
        .unwrap();
    let (status, c, message) = code(api.me(&sync_only.token).await);
    assert_eq!((status, c.as_str()), (403, "missing_scope"));
    assert_eq!(message, "this token lacks the account:read scope");

    let reader = api
        .create_token(
            &account.session,
            "reader",
            &["account:read".to_string()],
            TokenExpiry::Days(30),
        )
        .await
        .unwrap();
    assert_ne!(reader.id, sync_only.id);
    let me = api.me(&reader.token).await.unwrap();
    assert_eq!(me.client_id, account.client_id);
    let listed = api.sessions(&reader.token).await.unwrap();
    let mine = listed.iter().find(|s| s.id == reader.id).unwrap();
    assert_eq!(mine.kind, "token");
    // A token always has `sync` too.
    assert_eq!(mine.scopes, vec!["account:read", "sync"]);
    assert!(mine.current);
    assert!(mine.expires_ms.is_some());

    // A time in the past is refused by the server.
    let (status, c, _) = code(
        api.create_token(
            &account.session,
            "late",
            &["sync".to_string()],
            TokenExpiry::At(1),
        )
        .await,
    );
    assert_eq!((status, c.as_str()), (400, "expires_invalid"));
}

#[tokio::test]
async fn sessions_list_and_revoke() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let other = account.device().await;
    let api = api(&server);
    let list = api.sessions(&account.session).await.unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().all(|s| s.kind == "device"));
    let current: Vec<_> = list.iter().filter(|s| s.current).collect();
    assert_eq!(current.len(), 1);
    let other_id = list.iter().find(|s| !s.current).unwrap().id;

    api.revoke(&account.session, other_id).await.unwrap();
    assert_eq!(
        api.me(&other.session).await.unwrap_err(),
        VelvetError::SignedOut
    );
    assert_eq!(api.sessions(&account.session).await.unwrap().len(), 1);
    let (status, c, _) = code(api.revoke(&account.session, other_id).await);
    assert_eq!((status, c.as_str()), (404, "not_found"));
}

/// `account`'s setup code, and a new device that has used it.
async fn linking(
    server: &VelvetServer,
    account: &Account,
) -> (Linker<ReqwestHttp>, Joiner<ReqwestHttp>) {
    let mut old = Linker::start(api(server), account.session.clone())
        .await
        .unwrap();
    assert_eq!(old.poll().await.unwrap(), LinkState::Open);
    let code = LinkCode::parse(&old.code()).unwrap();
    let mut new = Joiner::start(api(server), &code, "Chrome,\nWindows")
        .await
        .unwrap();
    assert!(new.poll().await.unwrap().is_none());
    (old, new)
}

fn linked(account: &Account) -> Linked {
    Linked {
        key: account.key.clone(),
        key_format: account.format,
        client_id: account.client_id,
        email: "ana@example.com".into(),
    }
}

#[tokio::test]
async fn a_wrong_number_or_a_no_links_nothing() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let (mut old, mut new) = linking(&server, &account).await;
    let LinkState::Asks { numbers, .. } = old.poll().await.unwrap() else {
        panic!("it should ask");
    };
    // Asked again, the numbers stay.
    assert!(
        matches!(old.poll().await.unwrap(), LinkState::Asks { numbers: n, .. } if n == numbers)
    );
    let wrong = numbers.into_iter().find(|n| *n != new.number()).unwrap();
    let (_, c, _) = code(old.choose(wrong, &linked(&account)).await);
    assert_eq!(c, "wrong_number");
    // No second try, whatever the server heard.
    let right = old.choose(new.number(), &linked(&account)).await;
    assert_eq!(code(right).1, "wrong_number");
    assert_eq!(code(new.poll().await).1, "pairing_denied");
    assert_eq!(code(old.poll().await).1, "wrong_number");

    let (old, mut new) = linking(&server, &account).await;
    old.deny().await.unwrap();
    assert_eq!(code(new.poll().await).1, "pairing_denied");
    // The code is used up.
    let used = LinkCode::parse(&old.code()).unwrap();
    let again = Joiner::start(api(&server), &used, "phone").await;
    assert_eq!(code(again.map(|_| ())).1, "pairing_used");
}

/// The key that comes over must be the one for the session that does.
#[tokio::test]
async fn a_key_of_other_data_is_not_taken() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let (mut old, new) = linking(&server, &account).await;
    old.poll().await.unwrap();
    let other = Linked {
        client_id: uuid::Uuid::new_v4(),
        ..linked(&account)
    };
    assert_eq!(
        code(old.choose(new.number(), &other).await).1,
        "key_changed"
    );
    assert_eq!(
        api(&server).sessions(&account.session).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn password_change_revokes_listed_sessions() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let listed = account.device().await;
    let kept = account.device().await;
    let api = api(&server);
    let sessions = api.sessions(&listed.session).await.unwrap();
    let listed_id = sessions.iter().find(|s| s.current).unwrap().id;
    let new = "a different long password";

    let (status, c, _) = code(
        api.change_password(&account.session, "wrong password", new, &[listed_id])
            .await,
    );
    assert_eq!((status, c.as_str()), (401, "wrong_password"));

    api.change_password(&account.session, PASSWORD, new, &[listed_id])
        .await
        .unwrap();
    assert_eq!(
        api.me(&listed.session).await.unwrap_err(),
        VelvetError::SignedOut
    );
    api.me(&kept.session).await.unwrap();
    api.me(&account.session).await.unwrap();
    api.login(&account.email, new, "x", None).await.unwrap();
    let (_, c, _) = code(api.login(&account.email, PASSWORD, "x", None).await);
    assert_eq!(c, "wrong_credentials");
}

#[tokio::test]
async fn rotation_calls() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let api = api(&server);
    let pending = api.rotate_begin(&account.session, PASSWORD).await.unwrap();
    assert_ne!(pending, account.client_id);
    let (status, c, _) = code(api.rotate_commit(&account.session, PASSWORD).await);
    assert_eq!((status, c.as_str()), (409, "rotation_incomplete"));
    api.rotate_abort(&account.session, PASSWORD).await.unwrap();
    let (status, c, _) = code(api.rotate_commit(&account.session, PASSWORD).await);
    assert_eq!((status, c.as_str()), (409, "no_rotation"));
    let (_, c, _) = code(api.rotate_begin(&account.session, "wrong password").await);
    assert_eq!(c, "wrong_password");
}

#[tokio::test]
async fn check_password_accepts_the_right_password() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    api(&server)
        .check_password(&account.session, PASSWORD)
        .await
        .unwrap();
}

#[tokio::test]
async fn check_password_wrong_is_an_account_error() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let (status, c, _) = code(
        api(&server)
            .check_password(&account.session, "not the password")
            .await,
    );
    assert_eq!((status, c.as_str()), (401, "wrong_password"));
}

#[tokio::test]
async fn delete_account_signs_out() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let api = api(&server);
    let (_, c, _) = code(api.delete_account(&account.session, "wrong password").await);
    assert_eq!(c, "wrong_password");
    api.delete_account(&account.session, PASSWORD)
        .await
        .unwrap();
    assert_eq!(
        api.me(&account.session).await.unwrap_err(),
        VelvetError::SignedOut
    );
    let (_, c, _) = code(api.login(&account.email, PASSWORD, "x", None).await);
    assert_eq!(c, "wrong_credentials");
}

#[tokio::test]
async fn email_calls_are_accepted() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    let api = api(&server);
    api.verify_resend(&account.session).await.unwrap();
    api.reset_request(&account.email).await.unwrap();
    api.reset_request("nobody@example.test").await.unwrap();
}

#[tokio::test]
async fn unreachable_server_is_sync_unreachable() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = ServerUrl::parse(&format!("http://127.0.0.1:{port}/sync")).unwrap();
    let api = AccountApi::new(url, ReqwestHttp::new().unwrap());
    assert!(matches!(
        api.info().await,
        Err(VelvetError::SyncUnreachable(_))
    ));
    let session = Session::new("A".repeat(43)).unwrap();
    match api.me(&session).await {
        Err(VelvetError::SyncUnreachable(m)) => assert!(!m.contains(&"A".repeat(43)), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn test_accounts_are_seeded() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let account = Account::new(&server).await;
    assert!(account.email.starts_with("t-") && account.email.ends_with("@example.test"));
    assert_eq!(account.password, PASSWORD);
    assert_eq!(account.format, KeyFormat::Raw);
    assert_eq!(account.server.as_str(), server.url);
    let cfg = account.config(true);
    assert_eq!(
        cfg.url,
        format!("{}/s/{}", server.url, account.session.as_str())
    );
    assert_eq!(cfg.client_id, account.client_id);
    assert_eq!(cfg.secret, account.key.secret(KeyFormat::Raw));
    assert!(cfg.avoid_snapshots);

    let device = account.device().await;
    assert_ne!(device.session, account.session);
    assert_eq!(device.client_id, account.client_id);
    assert_eq!(device.key, account.key);
}

async fn device() -> Engine {
    Engine::open_in_memory(EngineConfig { tz: chrono_tz::UTC })
        .await
        .unwrap()
}

async fn add(e: &Engine, title: &str) {
    e.exec(Command::AddTask(NewTask {
        list: ListKey::MyTasks,
        parent: None,
        title: title.into(),
        details: String::new(),
        when: None,
        deadline: None,
        starred: false,
        repeat: None,
        nag: None,
        priority: None,
        tags: vec![],
    }))
    .await
    .unwrap();
}

fn titles(e: &Engine) -> BTreeSet<String> {
    e.snapshot()
        .tasks
        .values()
        .filter(|t| t.status != TaskStatus::Deleted)
        .map(|t| t.title.clone())
        .collect()
}

/// A linked device syncs: the key it got decrypts A's tasks on B.
#[tokio::test]
async fn a_paired_device_syncs() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let a = Account::new(&server).await;
    let ea = device().await;
    add(&ea, "from a").await;
    assert!(ea.sync(a.config(false)).await.unwrap().sent);

    let (mut old, mut new) = linking(&server, &a).await;
    let LinkState::Asks { device_name, .. } = old.poll().await.unwrap() else {
        panic!("it should ask");
    };
    assert_eq!(device_name, "Chrome, Windows");
    old.choose(new.number(), &linked(&a)).await.unwrap();
    assert_eq!(old.poll().await.unwrap(), LinkState::Linking);
    let (signed, got) = new.poll().await.unwrap().expect("linked");
    assert_eq!(old.poll().await.unwrap(), LinkState::Linked);
    assert_eq!(got, linked(&a));
    let b = Account {
        server: new.server().clone(),
        session: signed.session,
        client_id: signed.client_id,
        key: got.key,
        format: signed.key_format,
        ..a.clone()
    };
    let eb = device().await;
    assert!(eb.sync(b.config(false)).await.unwrap().changed);
    assert!(titles(&eb).contains("from a"));
    add(&eb, "from b").await;
    assert!(eb.sync(b.config(false)).await.unwrap().sent);
    assert!(ea.sync(a.config(false)).await.unwrap().changed);
    assert_eq!(
        titles(&ea),
        BTreeSet::from(["from a".to_string(), "from b".to_string()])
    );
}

#[tokio::test]
async fn info_reports_push() {
    let Some(server) = spawn_velvet_server() else {
        return;
    };
    let info = api(&server).info().await.unwrap();
    assert!(info.push);
    let key = info.vapid_public_key.expect("a VAPID public key");
    // A base64url, uncompressed P-256 point: 65 bytes.
    assert_eq!(key.len(), 87, "{key}");
    assert!(key.starts_with('B'), "{key}");
}
