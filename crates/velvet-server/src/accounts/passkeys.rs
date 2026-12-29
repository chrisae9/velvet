//! Passkeys (WebAuthn) as a second step: after the password, the browser signs
//! a challenge with a key that is bound to the web app's address.
//!
//! - `POST second-step/passkeys {password}` → `{challenge, rp_id, algorithms,
//!   user_id, user_name, exclude}`, for the browser to make one.
//! - `POST second-step/passkeys/confirm {name, id, client_data,
//!   authenticator_data, public_key}` → `{recovery_codes}`: keeps it; recovery
//!   codes come with the first thing that turns two-step sign-in on.
//! - `POST second-step/passkeys/remove {password, id}` → `204`.
//! - `POST login/second-step {email, password}` → `{app, passkey}`: what the
//!   account can use; `passkey` is `{challenge, rp_id, credentials}`.
//!
//! Bytes are base64url. A challenge is for one account and one purpose, works
//! once, for a few minutes, until the server restarts. The keys' counters aren't
//! kept: synced passkeys don't count, and a clone couldn't be told apart.
//! Attestation isn't asked for: the person's own browser says what it made.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use ring::digest::{SHA256, digest};
use ring::hmac;
use ring::signature::{ECDSA_P256_SHA256_ASN1, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::api::{ApiError, ApiResult, check_password, device_caller, json, no_content, read_json};
use super::db::{Account, Db, Result as DbResult};
use super::second_step::{IS_ON, new_recovery_codes, random, set_recovery_codes, with_password};
use super::secret::{base64url, base64url_decode, check_name};
use crate::mail::{self, SecondStep};
use crate::{AppState, config::Config};

/// ES256 and RS256 (COSE's numbers): what `verify` knows, and what every
/// authenticator offers one of.
const ALGORITHMS: [i32; 2] = [-7, -257];
const CHALLENGE_MS: i64 = 5 * 60 * 1000;
const MAX_PASSKEYS: i64 = 20;
/// WebAuthn's own limit.
const MAX_ID_BYTES: usize = 1023;

/// The address passkeys are bound to.
pub(super) struct Site {
    /// The host name.
    pub(super) rp_id: String,
    origin: String,
}

/// `None` where browsers don't allow passkeys: an address without a host
/// name, or without https (other than localhost).
pub(super) fn site(cfg: &Config) -> Option<Site> {
    let url = reqwest::Url::parse(&cfg.web_url).ok()?;
    let rp_id = url.domain()?.to_string();
    let local = rp_id == "localhost" || rp_id.ends_with(".localhost");
    (url.scheme() == "https" || local).then(|| Site {
        rp_id,
        origin: url.origin().ascii_serialization(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum For {
    Adding,
    SigningIn,
}

impl For {
    /// The `type` the browser signs.
    fn kind(self) -> &'static str {
        match self {
            For::Adding => "webauthn.create",
            For::SigningIn => "webauthn.get",
        }
    }
}

/// Challenges carry their account, purpose and time under a MAC, so none has to
/// be kept until it is answered and no number of new ones pushes one out. Only
/// the answered ones are remembered, until they'd expire.
pub(crate) struct Challenges {
    key: hmac::Key,
    used: Mutex<HashMap<String, i64>>,
}

impl Default for Challenges {
    fn default() -> Self {
        Challenges {
            key: hmac::Key::new(hmac::HMAC_SHA256, &random::<32>()),
            used: Mutex::default(),
        }
    }
}

/// Random bytes, then when it expires (ms); the MAC follows.
const NONCE: usize = 16;
const SIGNED: usize = NONCE + 8;

impl Challenges {
    fn mac_input(account: i64, purpose: For, signed: &[u8]) -> Vec<u8> {
        let mut m = purpose.kind().as_bytes().to_vec();
        m.extend(account.to_be_bytes());
        m.extend(signed);
        m
    }

    fn make(&self, account: i64, purpose: For, now_ms: i64) -> String {
        let mut value = random::<NONCE>().to_vec();
        value.extend((now_ms + CHALLENGE_MS).to_be_bytes());
        let mac = hmac::sign(&self.key, &Self::mac_input(account, purpose, &value));
        value.extend(mac.as_ref());
        base64url(&value)
    }

    /// Uses `value` up: whether it was made for this and still counts.
    fn take(&self, value: &str, account: i64, purpose: For, now_ms: i64) -> bool {
        let Some(bytes) = base64url_decode(value) else {
            return false;
        };
        let Some((signed, mac)) = bytes.split_at_checked(SIGNED) else {
            return false;
        };
        if hmac::verify(&self.key, &Self::mac_input(account, purpose, signed), mac).is_err() {
            return false;
        }
        let until_ms = i64::from_be_bytes(signed[NONCE..].try_into().expect("8 bytes"));
        if until_ms <= now_ms {
            return false;
        }
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        used.retain(|_, until| *until > now_ms);
        // The bytes again, not `value`: they have one spelling.
        used.insert(base64url(&bytes), until_ms).is_none()
    }
}

/// The browser's account of what was signed.
#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: bool,
}

/// The challenge in `client_data`, if it is for `purpose` on this site.
fn challenge_in(client_data: &[u8], purpose: For, site: &Site) -> Option<String> {
    let c: ClientData = serde_json::from_slice(client_data).ok()?;
    (c.kind == purpose.kind() && c.origin == site.origin && !c.cross_origin).then_some(c.challenge)
}

const USER_PRESENT: u8 = 0x01;
const HAS_CREDENTIAL: u8 = 0x40;

/// The part of the authenticator's data every answer has: made for this site,
/// with someone there. Returns the flags.
fn flags_for(data: &[u8], site: &Site) -> Option<u8> {
    let flags = *data.get(32)?;
    let ours = data.len() >= 37
        && data[..32] == *digest(&SHA256, site.rp_id.as_bytes()).as_ref()
        && flags & USER_PRESENT != 0;
    ours.then_some(flags)
}

/// The id of the credential a new passkey's data is about.
fn new_credential_id(data: &[u8], site: &Site) -> Option<Vec<u8>> {
    if flags_for(data, site)? & HAS_CREDENTIAL == 0 {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([*data.get(53)?, *data.get(54)?]));
    let id = data.get(55..55 + len)?;
    (!id.is_empty() && len <= MAX_ID_BYTES).then(|| id.to_vec())
}

/// A public key as browsers hand it out (SubjectPublicKeyInfo).
enum PublicKey<'a> {
    P256(&'a [u8]),
    Rsa(&'a [u8]),
}

fn public_key(spki: &[u8]) -> Option<PublicKey<'_>> {
    // SEQUENCE { SEQUENCE { ecPublicKey, prime256v1 }, BIT STRING { point } }
    const P256: &[u8] = &[
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    if let Some(point) = spki.strip_prefix(P256) {
        return (point.len() == 65 && point[0] == 4).then_some(PublicKey::P256(point));
    }
    // SEQUENCE { SEQUENCE { rsaEncryption, NULL }, BIT STRING { key } }
    const RSA: &[u8] = &[
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    let bits = long_value(spki, 0x30)?.strip_prefix(RSA)?;
    let key = long_value(bits, 0x03)?.strip_prefix(&[0])?;
    // The smallest `verify` takes is 2048 bits.
    (key.len() >= 256).then_some(PublicKey::Rsa(key))
}

/// The value of a DER element that is all of `der` and has a two-byte length,
/// as every part of an RSA key of 2048 bits or more has.
fn long_value(der: &[u8], tag: u8) -> Option<&[u8]> {
    let [t, 0x82, a, b, value @ ..] = der else {
        return None;
    };
    (*t == tag && value.len() == usize::from(u16::from_be_bytes([*a, *b]))).then_some(value)
}

fn verify(spki: &[u8], message: &[u8], signature: &[u8]) -> bool {
    match public_key(spki) {
        Some(PublicKey::P256(k)) => UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, k)
            .verify(message, signature)
            .is_ok(),
        Some(PublicKey::Rsa(k)) => UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, k)
            .verify(message, signature)
            .is_ok(),
        None => false,
    }
}

/// A passkey's answer to a sign-in's challenge.
#[derive(Deserialize)]
pub(super) struct Answer {
    id: String,
    client_data: String,
    authenticator_data: String,
    signature: String,
}

struct Signed {
    id: Vec<u8>,
    challenge: String,
    message: Vec<u8>,
    signature: Vec<u8>,
}

/// What `answer` claims, if it is for a sign-in on this site; the signature is
/// still to be checked.
fn read_answer(answer: &Answer, site: &Site) -> Option<Signed> {
    let client_data = base64url_decode(&answer.client_data)?;
    let challenge = challenge_in(&client_data, For::SigningIn, site)?;
    let mut message = base64url_decode(&answer.authenticator_data)?;
    flags_for(&message, site)?;
    message.extend_from_slice(digest(&SHA256, &client_data).as_ref());
    Some(Signed {
        id: base64url_decode(&answer.id)?,
        challenge,
        message,
        signature: base64url_decode(&answer.signature)?,
    })
}

/// Whether `answer` is one of `account`'s passkeys answering its challenge.
pub(super) async fn check(
    state: &AppState,
    account: i64,
    answer: &Answer,
) -> Result<bool, ApiError> {
    let Some(signed) = site(&state.cfg).and_then(|site| read_answer(answer, &site)) else {
        return Ok(false);
    };
    if !state
        .passkey_challenges
        .take(&signed.challenge, account, For::SigningIn, state.now_ms())
    {
        return Ok(false);
    }
    let key = state.db.passkey_key(account, signed.id).await?;
    Ok(key.is_some_and(|key| verify(&key, &signed.message, &signed.signature)))
}

// The database.

struct Passkey {
    id: Vec<u8>,
    name: String,
    created_ms: i64,
}

enum Added {
    /// Two-step sign-in was off: now on, with these recovery codes.
    On(Vec<String>),
    More,
    /// Too many, or this one is there already.
    Refused,
}

enum Removed {
    No,
    Yes,
    /// It was the last thing that kept two-step sign-in on.
    Off,
}

impl Db {
    async fn passkeys(&self, account: i64) -> DbResult<Vec<Passkey>> {
        self.run(move |conn| {
            let mut q = conn.prepare(
                "SELECT credential_id, name, created_ms FROM passkeys
                 WHERE account_id = ?1 ORDER BY created_ms, rowid",
            )?;
            let all = q.query_map([account], |r| {
                Ok(Passkey {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    created_ms: r.get(2)?,
                })
            })?;
            Ok(all.collect::<Result<_, _>>()?)
        })
        .await
    }

    async fn passkey_key(&self, account: i64, id: Vec<u8>) -> DbResult<Option<Vec<u8>>> {
        self.run(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT public_key FROM passkeys
                     WHERE account_id = ?1 AND credential_id = ?2",
                    params![account, id],
                    |r| r.get(0),
                )
                .optional()?)
        })
        .await
    }

    async fn add_passkey(
        &self,
        account: i64,
        passkey: Passkey,
        key: Vec<u8>,
        codes: Vec<String>,
    ) -> DbResult<Added> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let was_on: bool = tx.query_row(IS_ON, [account], |r| r.get(0))?;
            let added = tx.execute(
                "INSERT INTO passkeys (account_id, credential_id, name, public_key, created_ms)
                 SELECT ?1, ?2, ?3, ?4, ?5
                 WHERE (SELECT COUNT(*) FROM passkeys WHERE account_id = ?1) < ?6
                 ON CONFLICT DO NOTHING",
                params![
                    account,
                    passkey.id,
                    passkey.name,
                    key,
                    passkey.created_ms,
                    MAX_PASSKEYS
                ],
            )?;
            if added == 0 {
                return Ok(Added::Refused);
            }
            if !was_on {
                set_recovery_codes(&tx, account, &codes)?;
            }
            tx.commit()?;
            Ok(if was_on {
                Added::More
            } else {
                Added::On(codes)
            })
        })
        .await
    }

    async fn remove_passkey(&self, account: i64, id: Vec<u8>) -> DbResult<Removed> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let removed = tx.execute(
                "DELETE FROM passkeys WHERE account_id = ?1 AND credential_id = ?2",
                params![account, id],
            )?;
            if removed == 0 {
                return Ok(Removed::No);
            }
            let on: bool = tx.query_row(IS_ON, [account], |r| r.get(0))?;
            if !on {
                set_recovery_codes(&tx, account, &[])?;
            }
            tx.commit()?;
            Ok(if on { Removed::Yes } else { Removed::Off })
        })
        .await
    }
}

/// For `GET second-step`.
pub(super) async fn list(state: &AppState, account: i64) -> Result<Value, ApiError> {
    let all = state.db.passkeys(account).await?;
    Ok(all
        .into_iter()
        .map(|p| json!({ "id": base64url(&p.id), "name": p.name, "created_ms": p.created_ms }))
        .collect())
}

/// What signing in to `account` can use, its password already right.
pub(super) async fn options(state: &AppState, account: &Account) -> Result<Value, ApiError> {
    let ids: Vec<String> = state
        .db
        .passkeys(account.id)
        .await?
        .iter()
        .map(|p| base64url(&p.id))
        .collect();
    let passkey = site(&state.cfg).filter(|_| !ids.is_empty()).map(|site| {
        let challenge = state
            .passkey_challenges
            .make(account.id, For::SigningIn, state.now_ms());
        json!({ "challenge": challenge, "rp_id": site.rp_id, "credentials": ids })
    });
    Ok(json!({
        "app": state.db.has_app(account.id).await?,
        "passkey": passkey,
    }))
}

// Settings.

#[derive(Deserialize)]
struct NewPasskey {
    name: String,
    id: String,
    client_data: String,
    authenticator_data: String,
    public_key: String,
}

#[derive(Deserialize)]
struct RemoveBody {
    password: String,
    id: String,
}

fn unavailable() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "passkeys_unavailable")
}

pub(super) async fn add(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let account = with_password(&state, req).await?.account;
    let site = site(&state.cfg).ok_or_else(unavailable)?;
    let exclude: Vec<String> = state
        .db
        .passkeys(account.id)
        .await?
        .iter()
        .map(|p| base64url(&p.id))
        .collect();
    let challenge = state
        .passkey_challenges
        .make(account.id, For::Adding, state.now_ms());
    json(
        StatusCode::OK,
        json!({
            "challenge": challenge,
            "rp_id": site.rp_id,
            "algorithms": ALGORITHMS,
            // Random, and the same for all of the account's passkeys.
            "user_id": base64url(account.uid.as_bytes()),
            "user_name": account.email,
            "exclude": exclude,
        }),
    )
}

/// The credential id and public key of `body`, and the challenge it answers.
fn read_new(body: &NewPasskey, site: &Site) -> Option<(Vec<u8>, Vec<u8>, String)> {
    let client_data = base64url_decode(&body.client_data)?;
    let challenge = challenge_in(&client_data, For::Adding, site)?;
    let data = base64url_decode(&body.authenticator_data)?;
    let id = new_credential_id(&data, site)?;
    let key = base64url_decode(&body.public_key)?;
    public_key(&key)?;
    (base64url(&id) == body.id).then_some((id, key, challenge))
}

pub(super) async fn confirm(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let account = device_caller(&state, &parts.headers).await?.account;
    let body: NewPasskey = read_json(body).await?;
    let name = check_name(&body.name)?;
    let site = site(&state.cfg).ok_or_else(unavailable)?;
    let refused = || ApiError::new(StatusCode::BAD_REQUEST, "passkey_refused");
    let (id, key, challenge) = read_new(&body, &site).ok_or_else(refused)?;
    let now = state.now_ms();
    if !state
        .passkey_challenges
        .take(&challenge, account.id, For::Adding, now)
    {
        return Err(ApiError::new(StatusCode::CONFLICT, "setup_expired"));
    }
    let passkey = Passkey {
        id,
        name,
        created_ms: now,
    };
    let codes = new_recovery_codes();
    let (codes, change) = match state
        .db
        .add_passkey(account.id, passkey, key, codes)
        .await?
    {
        Added::On(codes) => (Some(codes), SecondStep::On),
        Added::More => (None, SecondStep::PasskeyAdded),
        Added::Refused => return Err(refused()),
    };
    let (subject, text) = mail::second_step_changed(change);
    state.send_mail(account.email, subject, text);
    json(StatusCode::OK, json!({ "recovery_codes": codes }))
}

pub(super) async fn remove(State(state): State<Arc<AppState>>, req: Request) -> ApiResult {
    let (parts, body) = req.into_parts();
    let caller = device_caller(&state, &parts.headers).await?;
    let body: RemoveBody = read_json(body).await?;
    check_password(&state, &parts, &caller.account, body.password).await?;
    let account = caller.account;
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "not_found");
    let id = base64url_decode(&body.id).ok_or_else(not_found)?;
    let (subject, text) = match state.db.remove_passkey(account.id, id).await? {
        Removed::No => return Err(not_found()),
        Removed::Yes => mail::second_step_changed(SecondStep::PasskeyRemoved),
        Removed::Off => mail::second_step_off(),
    };
    state.send_mail(account.email, subject, text);
    no_content()
}

#[cfg(test)]
mod tests {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

    use super::*;

    fn at(web_url: &str) -> Option<Site> {
        let mut cfg = Config::new(".".into());
        cfg.web_url = web_url.into();
        site(&cfg)
    }

    #[test]
    fn passkeys_need_a_host_name_and_https() {
        let s = at("https://tasks.example.com:8443/app").unwrap();
        assert_eq!(s.rp_id, "tasks.example.com");
        assert_eq!(s.origin, "https://tasks.example.com:8443");
        assert_eq!(
            at("https://Tasks.example.com").unwrap().origin,
            "https://tasks.example.com"
        );
        assert_eq!(
            at("http://localhost:5173").unwrap().origin,
            "http://localhost:5173"
        );
        for no in [
            "http://tasks.example.com",
            "https://192.168.1.5",
            "http://127.0.0.1:80",
            "https://[::1]",
            "http://notlocalhost",
        ] {
            assert!(at(no).is_none(), "{no}");
        }
    }

    #[test]
    fn a_challenge_works_once_for_its_account_and_purpose() {
        let c = Challenges::default();
        let one = c.make(1, For::SigningIn, 0);
        assert!(!c.take(&one, 2, For::SigningIn, 0));
        assert!(!c.take(&one, 1, For::Adding, 0));
        assert!(!c.take(&one, 1, For::SigningIn, CHALLENGE_MS));
        assert!(c.take(&one, 1, For::SigningIn, CHALLENGE_MS - 1));
        assert!(!c.take(&one, 1, For::SigningIn, 0));
        // Any number of others don't push one out, and a changed one is none.
        let one = c.make(1, For::SigningIn, 0);
        for _ in 0..1000 {
            c.make(1, For::SigningIn, 0);
        }
        let mut late = base64url_decode(&one).unwrap();
        late[SIGNED - 1] ^= 1;
        assert!(!c.take(&base64url(&late), 1, For::SigningIn, 0));
        assert!(!c.take(&one[..20], 1, For::SigningIn, 0));
        assert!(!Challenges::default().take(&one, 1, For::SigningIn, 0));
        assert!(c.take(&one, 1, For::SigningIn, 0));
        // The used ones go once they'd be too old anyway.
        let next = c.make(1, For::SigningIn, CHALLENGE_MS);
        assert!(c.take(&next, 1, For::SigningIn, CHALLENGE_MS));
        assert_eq!(c.used.lock().unwrap().len(), 1);
    }

    /// An RS256 key and signature made with Node's `crypto`.
    const RSA_KEY: &str = include_str!("passkey_rsa_key.txt");
    const RSA_SIG: &str = include_str!("passkey_rsa_sig.txt");

    #[test]
    fn verifies_what_browsers_hand_out() {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let mut spki = base64url_decode("MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgA").unwrap();
        spki.extend_from_slice(pair.public_key().as_ref());
        let sig = pair.sign(&rng, b"message").unwrap();
        assert!(verify(&spki, b"message", sig.as_ref()));
        assert!(!verify(&spki, b"massage", sig.as_ref()));
        assert!(!verify(&spki[..90], b"message", sig.as_ref()));

        let key = base64url_decode(RSA_KEY.trim()).unwrap();
        let sig = base64url_decode(RSA_SIG.trim()).unwrap();
        assert!(verify(&key, b"message", &sig));
        assert!(!verify(&key, b"massage", &sig));
        // Cut anywhere, or longer, it is no key.
        for n in 0..key.len() {
            assert!(public_key(&key[..n]).is_none(), "{n}");
        }
        assert!(public_key(&[&key[..], &[0]].concat()).is_none());
    }
}
