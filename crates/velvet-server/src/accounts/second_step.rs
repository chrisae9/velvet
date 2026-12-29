//! Two-step sign-in: after the password, `login` also wants a code from the
//! account's authenticator app (TOTP, RFC 6238: SHA-1, six digits, 30 seconds),
//! one of its [`passkeys`], or one of its recovery codes. Off until someone
//! adds an app or a passkey.
//!
//! It guards sign-in only. Whoever changes these settings has a signed-in
//! device and the password, so having a device is their second step; that is
//! also the way out for someone who lost the app and the codes. A password
//! reset leaves it on: the mailbox alone must not be enough.
//!
//! - `GET second-step` → `{app, passkeys, recovery_codes, rp_id}`: whether
//!   there is an app, the passkeys (`{id, name, created_ms}`), how many recovery
//!   codes are left, and the host passkeys can be added on (`null`: none).
//! - `POST second-step/app {password}` → `{secret, uri}`: a new secret, which
//!   counts once `POST second-step/app/confirm {code}` proves that an app has
//!   it. Until then a secret that is on stays in use. The first time, the
//!   answer has the recovery codes.
//! - `POST second-step/recovery-codes {password}` → new recovery codes.
//! - `POST second-step/off {password}` → `204`: forgets the app, the passkeys
//!   and the recovery codes.
//!
//! The database has the app's secret as it is, since the server computes the
//! codes from it. Recovery codes are stored as hashes.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::json;

use super::api::{
    ApiError, ApiResult, Caller, check_password, device_caller, json, limit_login, no_content,
    read_json,
};
use super::db::{Account, Db, Result as DbResult};
use super::passkeys::{self, Answer};
use super::secret::hash_token;
use crate::AppState;
use crate::mail::{self, SecondStep};

/// How long a code lasts, in seconds.
const STEP_SECS: i64 = 30;
/// Codes this many steps before or after now count too: clocks differ.
const DRIFT: i64 = 1;
/// A new secret must be confirmed within this time.
const SETUP_MS: i64 = 15 * 60 * 1000;
const RECOVERY_CODES: usize = 10;
/// Wrong app codes an account can get in a day, whoever sends them. Six digits
/// can be guessed, given enough tries. Recovery codes can't, so they keep
/// working after that.
const WRONG_CODES_PER_DAY: u32 = 20;
/// The wrong code in a day that sends the owner an email.
const ALERT_AT: u32 = 5;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// Base32 without padding (RFC 4648).
fn base32(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 8).div_ceil(5));
    for chunk in bytes.chunks(5) {
        let n = (0..5).fold(0u64, |n, i| {
            n << 8 | u64::from(chunk.get(i).copied().unwrap_or(0))
        });
        for i in 0..(chunk.len() * 8).div_ceil(5) {
            out.push(char::from(BASE32[(n >> (35 - 5 * i) & 0x1f) as usize]));
        }
    }
    out
}

pub(super) fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("the system's random number generator failed");
    bytes
}

/// The six digits for one 30-second step.
fn app_code(secret: &[u8], step: i64) -> u32 {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    let tag = hmac::sign(&key, &step.to_be_bytes());
    let tag = tag.as_ref();
    let at = usize::from(tag[19] & 0xf);
    let n = u32::from_be_bytes([tag[at], tag[at + 1], tag[at + 2], tag[at + 3]]);
    (n & 0x7fff_ffff) % 1_000_000
}

/// The step `code` is for, if it is right about now.
fn step_of(secret: &[u8], code: u32, now_ms: i64) -> Option<i64> {
    let now = now_ms / 1000 / STEP_SECS;
    (now - DRIFT..=now + DRIFT).find(|&step| app_code(secret, step) == code)
}

/// What someone typed: six digits are the app's, anything else is taken for a
/// recovery code. Spaces, dashes and case don't matter.
enum Typed {
    App(u32),
    Recovery(String),
}

fn typed(code: &str) -> Typed {
    let code: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    match code.parse() {
        Ok(n) if code.len() == 6 => Typed::App(n),
        _ => Typed::Recovery(code),
    }
}

/// Fresh recovery codes as people see them (`abcde-fghij`, 50 random bits).
pub(super) fn new_recovery_codes() -> Vec<String> {
    let one = || {
        let mut code = base32(&random::<7>()).to_ascii_lowercase();
        code.truncate(10);
        code.insert(5, '-');
        code
    };
    (0..RECOVERY_CODES).map(|_| one()).collect()
}

fn recovery_hash(code: &str) -> String {
    match typed(code) {
        Typed::Recovery(code) => hash_token(&code),
        Typed::App(_) => unreachable!("a recovery code has ten characters"),
    }
}

/// What an authenticator app reads from the QR code.
fn otpauth_uri(email: &str, secret: &str) -> String {
    let mut label = String::new();
    for b in email.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                label.push(char::from(b));
            }
            _ => label.push_str(&format!("%{b:02X}")),
        }
    }
    format!("otpauth://totp/Velvet:{label}?secret={secret}&issuer=Velvet")
}

// The database.

/// Whether two-step sign-in is on: there is an app or a passkey.
pub(super) const IS_ON: &str = "SELECT
    EXISTS (SELECT 1 FROM second_step WHERE account_id = ?1 AND secret IS NOT NULL)
    OR EXISTS (SELECT 1 FROM passkeys WHERE account_id = ?1)";

pub(super) fn set_recovery_codes(
    tx: &Transaction<'_>,
    account: i64,
    codes: &[String],
) -> DbResult<()> {
    tx.execute(
        "DELETE FROM recovery_codes WHERE account_id = ?1",
        [account],
    )?;
    for code in codes {
        tx.execute(
            "INSERT INTO recovery_codes (account_id, code_hash) VALUES (?1, ?2)",
            params![account, recovery_hash(code)],
        )?;
    }
    Ok(())
}

const LEFT: &str = "SELECT COUNT(*) FROM recovery_codes WHERE account_id = ?1";

impl Db {
    /// The app's secret, if there is one.
    async fn app_secret(&self, account: i64) -> DbResult<Option<Vec<u8>>> {
        self.run(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT secret FROM second_step WHERE account_id = ?1",
                    [account],
                    |r| r.get(0),
                )
                .optional()?
                .flatten())
        })
        .await
    }

    pub(crate) async fn has_second_step(&self, account: i64) -> DbResult<bool> {
        self.run(move |conn| Ok(conn.query_row(IS_ON, [account], |r| r.get(0))?))
            .await
    }

    pub(super) async fn has_app(&self, account: i64) -> DbResult<bool> {
        Ok(self.app_secret(account).await?.is_some())
    }

    /// Uses up `step` and every one before it: `false` if it already was, or if
    /// the secret is no longer `secret`.
    async fn use_step(&self, account: i64, secret: Vec<u8>, step: i64) -> DbResult<bool> {
        self.run(move |conn| {
            Ok(conn.execute(
                "UPDATE second_step SET last_step = ?3
                 WHERE account_id = ?1 AND secret = ?2 AND last_step < ?3",
                params![account, secret, step],
            )? > 0)
        })
        .await
    }

    /// Uses up a recovery code: how many are left, or `None` if it isn't one.
    async fn use_recovery_code(&self, account: i64, hash: String) -> DbResult<Option<u32>> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let used = tx.execute(
                "DELETE FROM recovery_codes WHERE account_id = ?1 AND code_hash = ?2",
                params![account, hash],
            )?;
            let left = tx.query_row(LEFT, [account], |r| r.get(0))?;
            tx.commit()?;
            Ok((used > 0).then_some(left))
        })
        .await
    }

    async fn recovery_codes_left(&self, account: i64) -> DbResult<u32> {
        self.run(move |conn| Ok(conn.query_row(LEFT, [account], |r| r.get(0))?))
            .await
    }

    /// Keeps `secret` until it is confirmed, in place of an earlier one.
    async fn propose_secret(&self, account: i64, secret: Vec<u8>, until_ms: i64) -> DbResult<()> {
        self.run(move |conn| {
            conn.execute(
                "INSERT INTO second_step (account_id, pending_secret, pending_until_ms)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (account_id) DO UPDATE
                 SET pending_secret = ?2, pending_until_ms = ?3",
                params![account, secret, until_ms],
            )?;
            Ok(())
        })
        .await
    }

    async fn proposed_secret(&self, account: i64, now_ms: i64) -> DbResult<Option<Vec<u8>>> {
        self.run(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT pending_secret FROM second_step
                     WHERE account_id = ?1 AND pending_secret IS NOT NULL
                         AND pending_until_ms > ?2",
                    params![account, now_ms],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .await
    }

    /// The proposed `secret` counts from now on, its code for `step` used up.
    /// With `codes` as the recovery codes if it was off before.
    async fn confirm_secret(
        &self,
        account: i64,
        secret: Vec<u8>,
        step: i64,
        codes: Vec<String>,
    ) -> DbResult<Confirmed> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let was_on: bool = tx.query_row(IS_ON, [account], |r| r.get(0))?;
            let had_app: Option<bool> = tx
                .query_row(
                    "SELECT secret IS NOT NULL FROM second_step
                     WHERE account_id = ?1 AND pending_secret = ?2",
                    params![account, secret],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(had_app) = had_app else {
                return Ok(Confirmed::Gone);
            };
            tx.execute(
                "UPDATE second_step SET secret = pending_secret, last_step = ?2,
                     pending_secret = NULL, pending_until_ms = NULL
                 WHERE account_id = ?1",
                params![account, step],
            )?;
            if !was_on {
                set_recovery_codes(&tx, account, &codes)?;
            }
            tx.commit()?;
            Ok(match (had_app, was_on) {
                (true, _) => Confirmed::Replaced,
                (false, true) => Confirmed::Added,
                (false, false) => Confirmed::On(codes),
            })
        })
        .await
    }

    /// Replaces the recovery codes: `false` if two-step sign-in is off.
    async fn replace_recovery_codes(&self, account: i64, codes: Vec<String>) -> DbResult<bool> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let on: bool = tx.query_row(IS_ON, [account], |r| r.get(0))?;
            if on {
                set_recovery_codes(&tx, account, &codes)?;
                tx.commit()?;
            }
            Ok(on)
        })
        .await
    }

    /// Forgets the app, the passkeys and the recovery codes: `false` if it was
    /// off.
    pub(crate) async fn remove_second_step(&self, account: i64) -> DbResult<bool> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let on = tx.query_row(IS_ON, [account], |r| r.get(0))?;
            for table in ["second_step", "passkeys", "recovery_codes"] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE account_id = ?1"),
                    [account],
                )?;
            }
            tx.commit()?;
            Ok(on)
        })
        .await
    }
}

enum Confirmed {
    /// Turned on, with these recovery codes.
    On(Vec<String>),
    /// It was on with a passkey: an app too now. The recovery codes stay.
    Added,
    /// Another app now. The recovery codes stay.
    Replaced,
    /// The secret is no longer the proposed one.
    Gone,
}

// Signing in.

fn wrong_code() -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, "wrong_code")
}

/// The second step of signing in to `account`, its password already right.
/// Without a `code` or a `passkey`, `401 second_step_required`, unless it is off.
pub(super) async fn check(
    state: &AppState,
    account: &Account,
    code: Option<&str>,
    passkey: Option<&Answer>,
) -> Result<(), ApiError> {
    if !state.db.has_second_step(account.id).await? {
        return Ok(());
    }
    if let Some(answer) = passkey {
        if passkeys::check(state, account.id, answer).await? {
            return Ok(());
        }
        alert(state, account);
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "wrong_passkey"));
    }
    let Some(code) = code.filter(|c| !c.trim().is_empty()) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "second_step_required",
        ));
    };
    match typed(code) {
        Typed::App(code) => {
            // Counted before it is looked at, so that many at once can't get past.
            let key = format!("app-code:{}", account.id);
            if !state.limiter.check(&key, WRONG_CODES_PER_DAY, DAY) {
                return Err(ApiError::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_codes",
                ));
            }
            if let Some(secret) = state.db.app_secret(account.id).await?
                && let Some(step) = step_of(&secret, code, state.now_ms())
                && state.db.use_step(account.id, secret, step).await?
            {
                state.limiter.uncount(&key);
                return Ok(());
            }
        }
        Typed::Recovery(code) => {
            let left = state
                .db
                .use_recovery_code(account.id, hash_token(&code))
                .await?;
            if let Some(left) = left {
                let (subject, body) = mail::recovery_code_used(left);
                state.send_mail(account.email.clone(), subject, body);
                return Ok(());
            }
        }
    }
    alert(state, account);
    Err(wrong_code())
}

/// After a wrong second step: whoever this is knows the password, so the owner
/// hears of it when it goes on.
fn alert(state: &AppState, account: &Account) {
    let id = account.id;
    if !state
        .limiter
        .check(&format!("wrong-code:{id}"), ALERT_AT - 1, DAY)
        && state.limiter.check(&format!("code-alert:{id}"), 1, DAY)
    {
        let (subject, body) = mail::wrong_codes();
        state.send_mail(account.email.clone(), subject, body);
    }
}

// Settings.

#[derive(Deserialize)]
struct PasswordOnly {
    password: String,
}

#[derive(Deserialize)]
struct CodeOnly {
    code: String,
}

pub(super) async fn with_password(state: &AppState, req: Request) -> Result<Caller, ApiError> {
    let (parts, body): (Parts, _) = req.into_parts();
    let caller = device_caller(state, &parts.headers).await?;
    let body: PasswordOnly = read_json(body).await?;
    check_password(state, &parts, &caller.account, body.password).await?;
    Ok(caller)
}

pub(super) async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> ApiResult {
    let account = device_caller(&state, &headers).await?.account.id;
    json(
        StatusCode::OK,
        json!({
            "app": state.db.has_app(account).await?,
            "passkeys": passkeys::list(&state, account).await?,
            "rp_id": passkeys::site(&state.cfg).map(|s| s.rp_id),
            "recovery_codes": state.db.recovery_codes_left(account).await?,
        }),
    )
}

pub(super) async fn app(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let account = with_password(&state, req).await?.account;
    let secret = random::<20>();
    state
        .db
        .propose_secret(account.id, secret.to_vec(), state.now_ms() + SETUP_MS)
        .await?;
    let secret = base32(&secret);
    let uri = otpauth_uri(&account.email, &secret);
    json(StatusCode::OK, json!({ "secret": secret, "uri": uri }))
}

pub(super) async fn confirm(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let account = device_caller(&state, &parts.headers).await?.account;
    let body: CodeOnly = read_json(body).await?;
    limit_login(&state, &parts, &account.email)?;
    let now = state.now_ms();
    let expired = || ApiError::new(StatusCode::CONFLICT, "setup_expired");
    let secret = state
        .db
        .proposed_secret(account.id, now)
        .await?
        .ok_or_else(expired)?;
    let step = match typed(&body.code) {
        Typed::App(code) => step_of(&secret, code, now),
        Typed::Recovery(_) => None,
    };
    let step = step.ok_or_else(wrong_code)?;
    let codes = new_recovery_codes();
    let (codes, change) = match state
        .db
        .confirm_secret(account.id, secret, step, codes)
        .await?
    {
        Confirmed::Gone => return Err(expired()),
        Confirmed::Replaced => (None, SecondStep::AppReplaced),
        Confirmed::Added => (None, SecondStep::AppAdded),
        Confirmed::On(codes) => (Some(codes), SecondStep::On),
    };
    let (subject, body) = mail::second_step_changed(change);
    state.send_mail(account.email, subject, body);
    json(StatusCode::OK, json!({ "recovery_codes": codes }))
}

pub(super) async fn recovery_codes(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let account = with_password(&state, req).await?.account;
    let codes = new_recovery_codes();
    if !state
        .db
        .replace_recovery_codes(account.id, codes.clone())
        .await?
    {
        return Err(ApiError::new(StatusCode::CONFLICT, "second_step_off"));
    }
    let (subject, body) = mail::new_recovery_codes();
    state.send_mail(account.email, subject, body);
    json(StatusCode::OK, json!({ "recovery_codes": codes }))
}

pub(super) async fn off(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let account = with_password(&state, req).await?.account;
    if state.db.remove_second_step(account.id).await? {
        let (subject, body) = mail::second_step_off();
        state.send_mail(account.email, subject, body);
    }
    no_content()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_codes_match_the_standard() {
        // RFC 6238, appendix B (SHA-1), the last six of its eight digits.
        let secret = b"12345678901234567890";
        for (secs, code) in [
            (59, 287_082),
            (1_111_111_109, 81_804),
            (1_111_111_111, 50_471),
            (1_234_567_890, 5_924),
            (2_000_000_000, 279_037),
            (20_000_000_000, 353_130),
        ] {
            assert_eq!(app_code(secret, secs / STEP_SECS), code, "{secs}");
            assert_eq!(
                step_of(secret, code, secs * 1000),
                Some(secs / STEP_SECS),
                "{secs}"
            );
        }
    }

    #[test]
    fn a_code_counts_one_step_early_and_late() {
        let secret = b"12345678901234567890";
        let code = app_code(secret, 1000);
        for (secs, right) in [
            (999 * 30 - 1, false),
            (999 * 30, true),
            (1002 * 30 - 1, true),
            (1002 * 30, false),
        ] {
            assert_eq!(step_of(secret, code, secs * 1000).is_some(), right);
        }
    }

    #[test]
    fn base32_matches_the_standard() {
        // RFC 4648, section 10, without the padding.
        for (plain, encoded) in [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foo", "MZXW6"),
            ("foob", "MZXW6YQ"),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI"),
        ] {
            assert_eq!(base32(plain.as_bytes()), encoded);
        }
    }

    #[test]
    fn typed_codes_ignore_spaces_dashes_and_case() {
        assert!(matches!(typed(" 012 345 "), Typed::App(12_345)));
        assert!(matches!(typed("12345"), Typed::Recovery(_)));
        for code in new_recovery_codes() {
            assert_eq!(code.len(), 11);
            let sloppy = format!(" {} ", code.replace('-', " ").to_uppercase());
            assert_eq!(recovery_hash(&sloppy), recovery_hash(&code));
        }
    }

    #[test]
    fn the_uri_escapes_the_address() {
        assert_eq!(
            otpauth_uri("a+b&c@example.com", "ABC"),
            "otpauth://totp/Velvet:a%2Bb%26c%40example.com?secret=ABC&issuer=Velvet"
        );
    }
}
