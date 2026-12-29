//! Linking a new device from one that is signed in. The server passes one
//! message each way, which it can't read (`velvet_core::linking`), and signs
//! the new device in once the signed-in one agreed.
//!
//! The signed-in device's session:
//! - `POST pair` → `201 {id, expires_ms}`. The id goes into the setup code.
//! - `POST pair/status {id}` → `{state, message}`: `open`, `joined` (with the
//!   new device's message), `approved`, `linked`, `denied`, `key_changed` or
//!   `expired`.
//! - `POST pair/approve {id, message, device_name, client_id}` → `204`. The
//!   same again is fine.
//! - `POST pair/deny {id}` → `204`.
//!
//! The new device, without a session:
//! - `POST pair/join {id, message}` → `{wait_token}`: the first one only.
//! - `POST pair/wait {wait_token}` → `{state}`, and once `linked` also
//!   `{uid, client_id, key_format, message}`: from then on the wait token is
//!   its session's token. Asking again gives the same.
//!
//! Only device sessions may link devices: a linked one can do everything.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::api::{
    ApiError, ApiResult, MINUTE, client_ip, device_caller, json, limit, no_content, read_json,
};
use super::db::{Account, Db, Result as DbResult, SessionKind};
use super::scopes::Scopes;
use super::secret::{check_name, hash_token, new_token};
use crate::{AppState, mail, ms};

/// Base64url of the 4096 bytes a message may have.
const MAX_MESSAGE: usize = 5462;
/// The new device has at least this long to pick its session up.
const PICK_UP_MS: i64 = 2 * 60 * 1000;
/// Each side asks every two seconds or so; an address may have several.
const POLLS_PER_MIN: u32 = 240;

struct Pairing {
    account: i64,
    state: String,
    hello: Option<String>,
    answer: Option<String>,
    device_name: Option<String>,
    client_id: Option<String>,
}

const PAIRING: &str = "SELECT account_id, state, hello, answer, device_name, client_id
    FROM pairings WHERE expires_ms > ?2 AND";

fn pairing_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Pairing> {
    Ok(Pairing {
        account: r.get(0)?,
        state: r.get(1)?,
        hello: r.get(2)?,
        answer: r.get(3)?,
        device_name: r.get(4)?,
        client_id: r.get(5)?,
    })
}

/// What a pairing that ended keeps: how, until it expires.
pub(super) const END: &str = "UPDATE pairings
    SET hello = NULL, answer = NULL, device_name = NULL, client_id = NULL, state =";

#[derive(PartialEq)]
enum Approved {
    Yes,
    KeyChanged,
    No,
}

/// What the new device hears.
enum Waited {
    /// Nothing to pick up (yet).
    State(String),
    /// Signed in; `new`: just now.
    Linked {
        message: String,
        new: Option<String>,
    },
}

impl Db {
    /// A new pairing by `session`, whose unfinished ones end.
    async fn create_pairing(
        &self,
        account: i64,
        session: i64,
        expires_ms: i64,
    ) -> DbResult<String> {
        let id = new_token();
        let hash = hash_token(&id);
        self.run(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM pairings WHERE session_id = ?1 AND state NOT IN ('approved', 'linked')",
                [session],
            )?;
            tx.execute(
                "INSERT INTO pairings (id_hash, account_id, session_id, expires_ms, state)
                 VALUES (?1, ?2, ?3, ?4, 'open')",
                params![hash, account, session, expires_ms],
            )?;
            Ok(tx.commit()?)
        })
        .await?;
        Ok(id)
    }

    /// `None` if there is no such pairing, `Some(false)` if it isn't open.
    async fn join_pairing(
        &self,
        id: &str,
        hello: String,
        wait_hash: String,
        now_ms: i64,
    ) -> DbResult<Option<bool>> {
        let hash = hash_token(id);
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let there = tx
                .query_row(
                    &format!("{PAIRING} id_hash = ?1"),
                    params![hash, now_ms],
                    pairing_row,
                )
                .optional()?;
            let Some(pairing) = there else {
                return Ok(None);
            };
            if pairing.state != "open" {
                return Ok(Some(false));
            }
            tx.execute(
                "UPDATE pairings SET state = 'joined', hello = ?2, wait_hash = ?3
                 WHERE id_hash = ?1",
                params![hash, hello, wait_hash],
            )?;
            tx.commit()?;
            Ok(Some(true))
        })
        .await
    }

    /// The pairing `id` that `session` made.
    async fn pairing(&self, id: &str, session: i64, now_ms: i64) -> DbResult<Option<Pairing>> {
        let hash = hash_token(id);
        self.run(move |conn| {
            Ok(conn
                .query_row(
                    &format!("{PAIRING} id_hash = ?1 AND session_id = ?3"),
                    params![hash, now_ms, session],
                    pairing_row,
                )
                .optional()?)
        })
        .await
    }

    async fn approve_pairing(
        &self,
        id: &str,
        session: i64,
        body: ApproveBody,
        now_ms: i64,
    ) -> DbResult<Approved> {
        let hash = hash_token(id);
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let there = tx
                .query_row(
                    &format!("{PAIRING} id_hash = ?1 AND session_id = ?3"),
                    params![hash, now_ms, session],
                    pairing_row,
                )
                .optional()?;
            let Some(pairing) = there else {
                return Ok(Approved::No);
            };
            let client_id = body.client_id.to_string();
            match pairing.state.as_str() {
                "joined" => {}
                // Its answer got lost: the same again.
                "approved" | "linked" if pairing.answer.as_ref() == Some(&body.message) => {
                    return Ok(Approved::Yes);
                }
                "key_changed" => return Ok(Approved::KeyChanged),
                _ => return Ok(Approved::No),
            }
            let current: String = tx.query_row(
                "SELECT client_id FROM accounts WHERE id = ?1",
                [pairing.account],
                |r| r.get(0),
            )?;
            if current != client_id {
                tx.execute(&format!("{END} 'key_changed' WHERE id_hash = ?1"), [hash])?;
                tx.commit()?;
                return Ok(Approved::KeyChanged);
            }
            tx.execute(
                "UPDATE pairings SET state = 'approved', hello = NULL, answer = ?2,
                     device_name = ?3, client_id = ?4, expires_ms = MAX(expires_ms, ?5)
                 WHERE id_hash = ?1",
                params![
                    hash,
                    body.message,
                    body.device_name,
                    client_id,
                    now_ms + PICK_UP_MS
                ],
            )?;
            tx.commit()?;
            Ok(Approved::Yes)
        })
        .await
    }

    /// Whether the pairing is over: not once it is approved.
    async fn deny_pairing(&self, id: &str, session: i64) -> DbResult<bool> {
        let hash = hash_token(id);
        self.run(move |conn| {
            conn.execute(
                &format!(
                    "{END} 'denied' WHERE id_hash = ?1 AND session_id = ?2
                         AND state IN ('open', 'joined')"
                ),
                params![hash, session],
            )?;
            let approved: bool = conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM pairings WHERE id_hash = ?1 AND session_id = ?2
                     AND state IN ('approved', 'linked'))",
                params![hash, session],
                |r| r.get(0),
            )?;
            Ok(!approved)
        })
        .await
    }

    /// Signs the new device in once its pairing is approved: `wait_hash` is
    /// then its session's. One transaction, so that a key replacement comes
    /// before it or after it.
    async fn wait_pairing(
        &self,
        wait_hash: String,
        now_ms: i64,
    ) -> DbResult<Option<(Waited, Account)>> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let there = tx
                .query_row(
                    &format!("{PAIRING} wait_hash = ?1"),
                    params![wait_hash, now_ms],
                    pairing_row,
                )
                .optional()?;
            let Some(pairing) = there else {
                return Ok(None);
            };
            let Some(account) = super::db::account_in(&tx, pairing.account)? else {
                return Ok(None);
            };
            let ready = matches!(pairing.state.as_str(), "approved" | "linked");
            let (true, Some(message)) = (ready, pairing.answer) else {
                return Ok(Some((Waited::State(pairing.state), account)));
            };
            if account.disabled {
                return Ok(Some((Waited::State(pairing.state), account)));
            }
            if pairing.client_id != Some(account.client_id.to_string()) {
                tx.execute(
                    &format!("{END} 'key_changed' WHERE wait_hash = ?1"),
                    [wait_hash],
                )?;
                tx.commit()?;
                return Ok(Some((Waited::State("key_changed".into()), account)));
            }
            if pairing.state == "linked" {
                let there: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM sessions WHERE token_hash = ?1)",
                    [wait_hash],
                    |r| r.get(0),
                )?;
                if !there {
                    return Ok(None); // signed out since
                }
                return Ok(Some((Waited::Linked { message, new: None }, account)));
            }
            let name = pairing.device_name.unwrap_or_default();
            tx.execute(
                "INSERT INTO sessions
                     (account_id, token_hash, kind, name, scopes, created_ms, last_used_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                params![
                    account.id,
                    wait_hash,
                    SessionKind::Device.as_str(),
                    name,
                    Scopes::ALL.names().join(" "),
                    now_ms
                ],
            )?;
            tx.execute(
                "UPDATE pairings SET state = 'linked' WHERE wait_hash = ?1",
                [wait_hash],
            )?;
            tx.commit()?;
            Ok(Some((
                Waited::Linked {
                    message,
                    new: Some(name),
                },
                account,
            )))
        })
        .await
    }
}

// Handlers.

#[derive(Deserialize)]
struct IdBody {
    id: String,
}

#[derive(Deserialize)]
struct JoinBody {
    id: String,
    message: String,
}

#[derive(Deserialize)]
struct ApproveBody {
    id: String,
    message: String,
    device_name: String,
    client_id: Uuid,
}

#[derive(Deserialize)]
struct WaitBody {
    wait_token: String,
}

fn check_message(message: &str) -> Result<(), ApiError> {
    if message.is_empty() || message.len() > MAX_MESSAGE {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad_request"));
    }
    Ok(())
}

fn gone() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "pairing_gone")
}

pub(super) async fn create(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult {
    let caller = device_caller(&state, &headers).await?;
    let expires_ms = state.now_ms() + ms(state.cfg.limits.pairing);
    let id = state
        .db
        .create_pairing(caller.account.id, caller.session.id, expires_ms)
        .await?;
    json(
        StatusCode::CREATED,
        json!({ "id": id, "expires_ms": expires_ms }),
    )
}

pub(super) async fn join(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let ip = client_ip(state.cfg.trust_forwarded, &parts.headers, &parts.extensions);
    let per_min = state.cfg.limits.rate_pair_per_min;
    limit(&state, &format!("pair:{ip}"), per_min, MINUTE)?;
    let body: JoinBody = read_json(body).await?;
    check_message(&body.message)?;
    let wait_token = new_token();
    let joined = state
        .db
        .join_pairing(
            &body.id,
            body.message,
            hash_token(&wait_token),
            state.now_ms(),
        )
        .await?;
    match joined {
        Some(true) => json(StatusCode::OK, json!({ "wait_token": wait_token })),
        Some(false) => Err(ApiError::new(StatusCode::CONFLICT, "pairing_used")),
        None => Err(gone()),
    }
}

pub(super) async fn status(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let caller = device_caller(&state, &parts.headers).await?;
    let key = format!("pair-status:{}", caller.session.id);
    limit(&state, &key, POLLS_PER_MIN, MINUTE)?;
    let body: IdBody = read_json(body).await?;
    let pairing = state
        .db
        .pairing(&body.id, caller.session.id, state.now_ms())
        .await?;
    let (state, message) = match pairing {
        Some(p) => (p.state, p.hello),
        None => ("expired".into(), None),
    };
    json(
        StatusCode::OK,
        json!({ "state": state, "message": message }),
    )
}

pub(super) async fn approve(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let caller = device_caller(&state, &parts.headers).await?;
    let mut body: ApproveBody = read_json(body).await?;
    check_message(&body.message)?;
    body.device_name = check_name(&body.device_name)?;
    let id = std::mem::take(&mut body.id);
    match state
        .db
        .approve_pairing(&id, caller.session.id, body, state.now_ms())
        .await?
    {
        Approved::Yes => no_content(),
        Approved::KeyChanged => Err(ApiError::new(StatusCode::CONFLICT, "key_changed")),
        Approved::No => Err(gone()),
    }
}

pub(super) async fn deny(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let caller = device_caller(&state, &parts.headers).await?;
    let body: IdBody = read_json(body).await?;
    if state.db.deny_pairing(&body.id, caller.session.id).await? {
        return no_content();
    }
    Err(ApiError::new(StatusCode::CONFLICT, "pairing_approved"))
}

pub(super) async fn wait(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let ip = client_ip(state.cfg.trust_forwarded, &parts.headers, &parts.extensions);
    limit(&state, &format!("pair-wait:{ip}"), POLLS_PER_MIN, MINUTE)?;
    let body: WaitBody = read_json(body).await?;
    let waited = state
        .db
        .wait_pairing(hash_token(&body.wait_token), state.now_ms())
        .await?;
    let Some((waited, account)) = waited else {
        return json(StatusCode::OK, json!({ "state": "expired" }));
    };
    if account.disabled {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "account_disabled"));
    }
    match waited {
        // The new device needn't know that it can be picked up in a moment.
        Waited::State(s) => json(StatusCode::OK, json!({ "state": s })),
        Waited::Linked { message, new } => {
            if let Some(name) = new {
                let (subject, text) = mail::device_linked(&name);
                state.send_mail(account.email, subject, text);
            }
            json(
                StatusCode::OK,
                json!({
                    "state": "linked",
                    "uid": account.uid,
                    "client_id": account.client_id,
                    "key_format": account.key_format,
                    "message": message,
                }),
            )
        }
    }
}
