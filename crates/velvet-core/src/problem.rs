//! What a sync that failed means for the person: one answer for the web app,
//! Android and the CLI. Each of them keeps its own session and key; this only
//! says what is wrong.

use crate::account::{AccountApi, Http};
use crate::engine::{Engine, is_choose_join};
use crate::error::VelvetError;
use crate::sync::Session;
use serde::Serialize;
use uuid::Uuid;

/// Why this device isn't syncing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum SyncProblem {
    /// The server didn't answer.
    Offline,
    /// The session is gone (revoked, expired, or the key was replaced on
    /// another device): the device deletes it, and keeps its key and tasks.
    SignedOut,
    /// The server refused the sync, and nothing says why.
    Rejected,
    /// The server's tasks don't continue this device's: a choice is needed.
    HistoryMismatch,
    EmailUnconfirmed,
    /// The account's key is being replaced.
    RotationInProgress,
    /// This device's own key replacement didn't settle.
    RotationUnfinished,
    /// The account was never subscribed.
    SubscriptionRequired,
    /// The account's subscription ended.
    SubscriptionLapsed,
    /// The server's operator disabled the account.
    Disabled,
    /// The data is from a newer Velvet.
    UpdateRequired,
    /// Anything else (storage, an answer Velvet can't read).
    Error,
}

/// The answer of [`why_sync_failed`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct SyncFailure {
    pub problem: SyncProblem,
    /// With `signed_out`: the server was restored to before this device's key.
    pub restored: bool,
    /// The account's client id, when the server said it isn't this device's.
    /// A device whose own pending key has it only has to adopt that key: it
    /// isn't signed out.
    pub account_now: Option<Uuid>,
    /// What to show instead of the app's own words, when the server has some:
    /// always with `subscription_required` and `subscription_lapsed`.
    pub message: Option<String>,
}

impl From<SyncProblem> for SyncFailure {
    fn from(problem: SyncProblem) -> SyncFailure {
        SyncFailure {
            problem,
            restored: false,
            account_now: None,
            message: None,
        }
    }
}

/// An error as it crosses into an app and back: [`VelvetError::kind`] and
/// [`VelvetError::code`].
#[derive(Debug, Clone, Copy)]
pub struct Failed<'a> {
    pub kind: &'a str,
    pub code: Option<&'a str>,
}

impl<'a> From<&'a VelvetError> for Failed<'a> {
    fn from(e: &'a VelvetError) -> Failed<'a> {
        Failed {
            kind: e.kind(),
            code: e.code(),
        }
    }
}

impl VelvetError {
    /// Tells errors of one [`VelvetError::kind`] apart: the server's code on
    /// an account error, `other_tasks` and `choose_join` on the refusals of a
    /// rejoin and a join.
    pub fn code(&self) -> Option<&str> {
        match self {
            VelvetError::Account { code, .. } => Some(code),
            e if crate::join::is_other_tasks(e) => Some("other_tasks"),
            e if is_choose_join(e) => Some("choose_join"),
            _ => None,
        }
    }
}

/// Why a sync (or a join or a rejoin) through `session` failed with `failed`.
/// `client_id`: the account's, as this device has it. The server's refusal of
/// a sync doesn't say why, nor whether a subscription ended or never began, so
/// then this asks it about the account.
pub async fn why_sync_failed<H: Http>(
    engine: &Engine,
    api: &AccountApi<H>,
    session: &Session,
    client_id: Uuid,
    failed: Failed<'_>,
) -> SyncFailure {
    match failed.kind {
        "sync_rejected" => why_rejected(engine, api, session, client_id).await,
        "not_subscribed" => why_not_subscribed(api, session).await,
        _ => problem_of(failed).into(),
    }
}

fn problem_of(failed: Failed<'_>) -> SyncProblem {
    match (failed.kind, failed.code) {
        ("sync_unreachable", _) => SyncProblem::Offline,
        ("signed_out", _) => SyncProblem::SignedOut,
        ("sync_rejected", _) => SyncProblem::Rejected,
        ("history_mismatch", _) | (_, Some("choose_join")) => SyncProblem::HistoryMismatch,
        ("email_unconfirmed", _) => SyncProblem::EmailUnconfirmed,
        ("rotation_in_progress", _) => SyncProblem::RotationInProgress,
        ("not_subscribed", _) => SyncProblem::SubscriptionLapsed,
        ("update_required", _) => SyncProblem::UpdateRequired,
        ("account", Some("account_disabled")) => SyncProblem::Disabled,
        _ => SyncProblem::Error,
    }
}

async fn why_not_subscribed<H: Http>(api: &AccountApi<H>, session: &Session) -> SyncFailure {
    let (sync, message) = match api.me(session).await {
        Ok(me) => match me.billing {
            Some(b) => (b.sync, b.sync_message),
            // It sells nothing: something in front of it answered.
            None => return SyncProblem::Error.into(),
        },
        Err(_) => (String::new(), None),
    };
    let problem = match sync.as_str() {
        // Renewed since the sync was refused: the next one goes through.
        "on" => return SyncProblem::Error.into(),
        "never" => SyncProblem::SubscriptionRequired,
        _ => SyncProblem::SubscriptionLapsed,
    };
    SyncFailure {
        message: message.or_else(|| Some(VelvetError::NotSubscribed.to_string())),
        ..problem.into()
    }
}

async fn why_rejected<H: Http>(
    engine: &Engine,
    api: &AccountApi<H>,
    session: &Session,
    client_id: Uuid,
) -> SyncFailure {
    let me = match api.me(session).await {
        Ok(me) => me,
        Err(e) => {
            return match problem_of((&e).into()) {
                p @ (SyncProblem::EmailUnconfirmed
                | SyncProblem::Disabled
                | SyncProblem::SignedOut) => p.into(),
                // Nothing more to learn: it did refuse the sync.
                _ => SyncProblem::Rejected.into(),
            };
        }
    };
    if me.client_id != client_id {
        // The key was replaced on another device: sign in again with the new
        // one. Or the server was restored to before it was. Only the words for
        // that are lost when it can't be told.
        let known = engine.knows_account(me.client_id, Some(client_id)).await;
        return SyncFailure {
            problem: SyncProblem::SignedOut,
            restored: known.unwrap_or(false),
            account_now: Some(me.client_id),
            message: None,
        };
    }
    // Unverified matters only where the server requires confirmation (on a
    // server without email every account is unverified).
    if !me.email_verified && api.info().await.is_ok_and(|i| i.email_confirmation) {
        return SyncProblem::EmailUnconfirmed.into();
    }
    SyncProblem::Rejected.into()
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;
    use crate::account::{HttpRequest, HttpResponse};
    use crate::engine::{CHOOSE_JOIN, EngineConfig};
    use crate::error::Result;
    use crate::sync::ServerUrl;
    use std::cell::RefCell;

    const ID: Uuid = Uuid::from_u128(1);
    const OTHER: Uuid = Uuid::from_u128(2);

    /// Answers `me` and `info`, and notes what was asked.
    struct Server {
        me: (u16, String),
        confirms: bool,
        asked: RefCell<Vec<String>>,
    }

    #[async_trait::async_trait(?Send)]
    impl Http for &Server {
        async fn call(&self, req: HttpRequest) -> Result<HttpResponse> {
            let route = req.url.rsplit('/').next().unwrap().to_string();
            let (status, body) = match route.as_str() {
                "me" if self.me.0 == 0 => {
                    self.asked.borrow_mut().push(route);
                    return Err(VelvetError::SyncUnreachable("no".into()));
                }
                "me" => self.me.clone(),
                "info" => (200, info(self.confirms)),
                _ => panic!("{}", req.url),
            };
            self.asked.borrow_mut().push(route);
            Ok(HttpResponse {
                status,
                body: body.into_bytes(),
                retry_after: None,
            })
        }
    }

    fn info(email_confirmation: bool) -> String {
        serde_json::json!({
            "signup": "open", "smtp": email_confirmation,
            "email_confirmation": email_confirmation, "version": "0",
        })
        .to_string()
    }

    fn me(client_id: Uuid, email_verified: bool) -> (u16, String) {
        let me = serde_json::json!({
            "email": "a@example.test", "email_verified": email_verified,
            "client_id": client_id, "key_format": 2,
        });
        (200, me.to_string())
    }

    fn refusal(status: u16, code: &str) -> (u16, String) {
        let body = serde_json::json!({"error": code, "message": "no"});
        (status, body.to_string())
    }

    /// The answer to a sync that failed with `e`, and what it asked the server.
    async fn why(e: VelvetError, me: (u16, String), confirms: bool) -> (SyncFailure, Vec<String>) {
        let engine = Engine::open_in_memory(EngineConfig { tz: chrono_tz::UTC })
            .await
            .unwrap();
        let server = Server {
            me,
            confirms,
            asked: RefCell::default(),
        };
        let api = AccountApi::new(ServerUrl::parse("http://h.example/sync").unwrap(), &server);
        let session = Session::new("t".repeat(43)).unwrap();
        let out = why_sync_failed(&engine, &api, &session, ID, (&e).into()).await;
        (out, server.asked.take())
    }

    #[tokio::test]
    async fn an_error_that_says_why_asks_nothing() {
        use SyncProblem::*;
        let disabled = VelvetError::Account {
            status: 403,
            code: "account_disabled".into(),
            message: String::new(),
        };
        for (e, problem) in [
            (VelvetError::SyncUnreachable("no".into()), Offline),
            (VelvetError::SignedOut, SignedOut),
            (VelvetError::HistoryMismatch("no".into()), HistoryMismatch),
            (
                VelvetError::InvalidInput(CHOOSE_JOIN.into()),
                HistoryMismatch,
            ),
            (VelvetError::EmailUnconfirmed, EmailUnconfirmed),
            (VelvetError::RotationInProgress, RotationInProgress),
            (VelvetError::UpdateRequired, UpdateRequired),
            (disabled, Disabled),
            (VelvetError::InvalidInput("no".into()), Error),
            (VelvetError::UnknownAccount("no".into()), Error),
            (VelvetError::Storage("no".into()), Error),
        ] {
            let (out, asked) = why(e.clone(), me(ID, true), false).await;
            assert_eq!(out, problem.into(), "{e:?}");
            assert!(asked.is_empty(), "{e:?}: {asked:?}");
        }
    }

    #[tokio::test]
    async fn a_refusal_asks_about_the_account() {
        use SyncProblem::*;
        for (me, confirms, problem) in [
            (me(ID, true), true, Rejected),
            (me(ID, false), true, EmailUnconfirmed),
            // A server without email: every account is unverified.
            (me(ID, false), false, Rejected),
            (refusal(403, "email_unconfirmed"), true, EmailUnconfirmed),
            (refusal(403, "account_disabled"), true, Disabled),
            (refusal(401, "signed_out"), true, SignedOut),
            (refusal(423, "rotation"), true, Rejected),
            (refusal(500, "internal"), true, Rejected),
            ((0, String::new()), true, Rejected),
        ] {
            let said = format!("{me:?} {confirms}");
            let (out, asked) = why(VelvetError::SyncRejected("no".into()), me, confirms).await;
            assert_eq!(out, problem.into(), "{said}");
            assert_eq!(asked[0], "me", "{said}");
        }
    }

    #[tokio::test]
    async fn without_a_subscription_the_server_says_what_to_show() {
        use SyncProblem::*;
        let billed = |billing: serde_json::Value| {
            let mut m: serde_json::Value = serde_json::from_str(&me(ID, true).1).unwrap();
            m["billing"] = billing;
            (200, m.to_string())
        };
        let own = VelvetError::NotSubscribed.to_string();
        let said = |sync: &str| billed(serde_json::json!({"sync": sync, "sync_message": "Pay."}));
        for (me, problem, message) in [
            (said("never"), SubscriptionRequired, Some("Pay.")),
            (said("read_only"), SubscriptionLapsed, Some("Pay.")),
            (said("off"), SubscriptionLapsed, Some("Pay.")),
            // Renewed in between.
            (billed(serde_json::json!({"sync": "on"})), Error, None),
            // A server without billing.
            (me(ID, true), Error, None),
            // It can't be asked: the core's own words.
            ((0, String::new()), SubscriptionLapsed, Some(own.as_str())),
            (
                refusal(403, "missing_scope"),
                SubscriptionLapsed,
                Some(&own),
            ),
        ] {
            let asked_with = format!("{me:?}");
            let (out, asked) = why(VelvetError::NotSubscribed, me, true).await;
            assert_eq!(out.problem, problem, "{asked_with}");
            assert_eq!(out.message.as_deref(), message, "{asked_with}");
            assert_eq!(asked, ["me"], "{asked_with}");
        }
    }

    #[tokio::test]
    async fn a_key_replaced_elsewhere_signs_out_and_says_which_account_it_is() {
        let refused = VelvetError::SyncRejected("no".into());
        let (out, _) = why(refused, me(OTHER, true), false).await;
        assert_eq!(
            out,
            SyncFailure {
                problem: SyncProblem::SignedOut,
                restored: false,
                account_now: Some(OTHER),
                message: None,
            }
        );
    }
}
