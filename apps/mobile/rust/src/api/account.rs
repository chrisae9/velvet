//! The account API, key forms, linking devices and the strength meter, plus
//! the session config every session op takes. Errors come from the core's
//! `VelvetError` and carry no token, key, password or setup code.

use super::engine::on_own_thread;
use super::types::*;
use futures::lock::Mutex;
use velvet_core::account::{AccountApi, Http, HttpRequest, HttpResponse, ReqwestHttp, TokenExpiry};
use velvet_core::key::{EncryptionKey, KeyFormat, parse_raw};
use velvet_core::link_device::{Joiner, Linker};
use velvet_core::linking::{LinkCode, Linked};
use velvet_core::min_app::{self, MinApp};
use velvet_core::sync::{ServerUrl, Session, SyncConfig, session_url};

/// A [`SessionConfigDto`], checked. Rust only.
#[flutter_rust_bridge::frb(ignore)]
pub(crate) struct SessionConfig {
    pub server: ServerUrl,
    pub session: Session,
    pub sync: SyncConfig,
}

/// Checks `c`. The error names no value: only which field is wrong.
pub(crate) fn session_config(c: SessionConfigDto) -> BridgeResult<SessionConfig> {
    let server = ServerUrl::parse(&c.server)?;
    let session = Session::new(c.token)?;
    let client_id = uuid::Uuid::parse_str(&c.client_id)
        .map_err(|_| invalid("bad session config: the client id isn't a uuid"))?;
    let key = parse_raw(&c.key)?;
    let format = KeyFormat::from_u8(c.key_format)?;
    // Phones avoid snapshots.
    let sync = SyncConfig::session(&server, &session, client_id, &key, format, true);
    Ok(SessionConfig {
        server,
        session,
        sync,
    })
}

pub(crate) fn api(server: &ServerUrl) -> BridgeResult<AccountApi<ReqwestHttp>> {
    Ok(AccountApi::new(server.clone(), ReqwestHttp::new()?))
}

pub(crate) fn server_api(server: &str) -> BridgeResult<AccountApi<ReqwestHttp>> {
    api(&ServerUrl::parse(server)?)
}

pub(crate) fn session(token: String) -> BridgeResult<Session> {
    Ok(Session::new(token)?)
}

/// `GET info` of the server at `server`.
pub async fn account_info(server: String) -> BridgeResult<ServerInfoDto> {
    let api = server_api(&server)?;
    on_own_thread(move || async move { Ok(api.info().await?.into()) }).await
}

/// Whether the server dropped this version. `known`: what the last check gave
/// to keep.
pub async fn app_check(
    server: String,
    known: Option<String>,
    now_ms: i64,
    again: bool,
) -> BridgeResult<AppCheckDto> {
    let api = server_api(&server)?;
    // (One that can't be read is asked for again.)
    let known = known.as_deref().and_then(MinApp::from_text);
    on_own_thread(move || async move {
        let out = min_app::check(&api, known, now_ms, again).await?;
        Ok(AppCheckDto {
            known: out.known.map(|k| k.to_text()),
            too_old: out.too_old,
        })
    })
    .await
}

/// A new account and this device's session on it.
pub async fn signup(
    server: String,
    email: String,
    password: String,
    device_name: String,
    invite: Option<String>,
) -> BridgeResult<SignedInDto> {
    let api = server_api(&server)?;
    on_own_thread(move || async move {
        min_app::supported(&api).await?;
        Ok(api
            .signup(&email, &password, &device_name, invite.as_deref(), None)
            .await?
            .into())
    })
    .await
}

/// `code`: the second step's.
pub async fn login(
    server: String,
    email: String,
    password: String,
    device_name: String,
    code: Option<String>,
) -> BridgeResult<SignedInDto> {
    let api = server_api(&server)?;
    on_own_thread(move || async move {
        min_app::supported(&api).await?;
        Ok(api
            .login(&email, &password, &device_name, code.as_deref())
            .await?
            .into())
    })
    .await
}

/// Revokes the session `token`.
pub async fn logout(server: String, token: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.logout(&s).await?) }).await
}

/// `tz`: the zone the subscription's dates are said in.
pub async fn me(server: String, token: String, tz: String) -> BridgeResult<MeDto> {
    // Only for dates in a sentence: an unknown zone mustn't fail a sign-in.
    let tz = parse_tz(&tz).unwrap_or(chrono_tz::UTC);
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(MeDto::new(api.me(&s).await?, tz)) }).await
}

/// The account's sessions: devices and agent tokens.
pub async fn sessions(server: String, token: String) -> BridgeResult<Vec<SessionInfoDto>> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move {
        Ok(api
            .sessions(&s)
            .await?
            .into_iter()
            .map(Into::into)
            .collect())
    })
    .await
}

pub async fn revoke_session(server: String, token: String, id: i64) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.revoke(&s, id).await?) }).await
}

/// Registers this session for UnifiedPush pushes at `endpoint`, encrypted to
/// the subscription keys (`p256dh`, `auth`: base64url).
pub async fn push_register(
    server: String,
    token: String,
    endpoint: String,
    p256dh: String,
    auth: String,
) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(
        move || async move { Ok(api.push_register(&s, &endpoint, &p256dh, &auth).await?) },
    )
    .await
}

/// Removes this session's push registration.
pub async fn push_unregister(server: String, token: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.push_unregister(&s).await?) }).await
}

/// A new agent token with `scopes`, shown once.
pub async fn create_token(
    server: String,
    token: String,
    name: String,
    scopes: Vec<String>,
    expiry: TokenExpiryDto,
) -> BridgeResult<NewTokenDto> {
    let api = server_api(&server)?;
    let s = session(token)?;
    let expiry = match expiry {
        TokenExpiryDto::Never => TokenExpiry::Never,
        TokenExpiryDto::Days(d) => TokenExpiry::Days(d),
        TokenExpiryDto::Through { date, tz } => {
            TokenExpiry::through_date(&date, &parse_tz(&tz)?, chrono::Utc::now())?
        }
    };
    on_own_thread(move || async move {
        let t = api.create_token(&s, &name, &scopes, expiry).await?;
        Ok(NewTokenDto {
            token: t.token.as_str().to_string(),
            id: t.id,
        })
    })
    .await
}

/// Changes the password and signs out the sessions in `revoke`.
pub async fn change_password(
    server: String,
    token: String,
    current: String,
    new: String,
    revoke: Vec<i64>,
) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(
        move || async move { Ok(api.change_password(&s, &current, &new, &revoke).await?) },
    )
    .await
}

/// Fails with `account` and the code `wrong_password` for a wrong password.
pub async fn check_password(server: String, token: String, password: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.check_password(&s, &password).await?) }).await
}

pub async fn verify_resend(server: String, token: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.verify_resend(&s).await?) }).await
}

pub async fn reset_request(server: String, email: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    on_own_thread(move || async move { Ok(api.reset_request(&email).await?) }).await
}

type Held<T> = std::sync::Mutex<Option<(String, std::sync::Arc<Mutex<T>>)>>;

/// The device being linked from here, and this device being linked, by their
/// setup code: the latest one of each.
static LINKER: Held<Linker<OneCallHttp>> = std::sync::Mutex::new(None);
static JOINER: Held<Joiner<OneCallHttp>> = std::sync::Mutex::new(None);

fn hold<T>(held: &Held<T>, code: &str, t: T) {
    let new = Some((code.to_string(), std::sync::Arc::new(Mutex::new(t))));
    *held.lock().unwrap_or_else(|e| e.into_inner()) = new;
}

fn held<T>(held: &Held<T>, code: &str) -> BridgeResult<std::sync::Arc<Mutex<T>>> {
    match &*held.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((c, t)) if c == code => Ok(t.clone()),
        _ => Err(invalid("This setup code has expired. Make a new one.")),
    }
}

/// Its secrets go once it is over.
fn forget<T>(held: &Held<T>, code: &str) {
    let mut now = held.lock().unwrap_or_else(|e| e.into_inner());
    if now.as_ref().is_some_and(|(c, _)| c == code) {
        *now = None;
    }
}

/// A client for each request: each bridge call runs on a runtime of its own,
/// which a client that lives longer would outlast.
#[derive(Clone)]
#[flutter_rust_bridge::frb(ignore)]
struct OneCallHttp;

impl Http for OneCallHttp {
    fn call<'a, 'b>(
        &'a self,
        req: HttpRequest,
    ) -> std::pin::Pin<Box<dyn Future<Output = velvet_core::Result<HttpResponse>> + 'b>>
    where
        'a: 'b,
        Self: 'b,
    {
        Box::pin(async move { ReqwestHttp::new()?.call(req).await })
    }
}

fn one_call_api(server: ServerUrl) -> AccountApi<OneCallHttp> {
    AccountApi::new(server, OneCallHttp)
}

/// Starts linking another device: the setup code. It ends the one before.
pub async fn link_start(server: String, token: String) -> BridgeResult<String> {
    let api = one_call_api(ServerUrl::parse(&server)?);
    let s = session(token)?;
    on_own_thread(move || async move {
        let linker = Linker::start(api, s).await?;
        let code = linker.code();
        hold(&LINKER, &code, linker);
        Ok(code)
    })
    .await
}

/// How far the setup code `code` got; an error ends it.
pub async fn link_poll(code: String) -> BridgeResult<LinkStateDto> {
    let l = held(&LINKER, &code)?;
    on_own_thread(move || async move {
        let state = l.lock().await.poll().await?.into();
        if state == LinkStateDto::Linked {
            forget(&LINKER, &code);
        }
        Ok(state)
    })
    .await
}

/// The number the person chose; the wrong one ends the pairing. The new
/// device gets `cfg`'s key.
pub async fn link_choose(
    code: String,
    number: u8,
    cfg: SessionConfigDto,
    email: String,
) -> BridgeResult<()> {
    let l = held(&LINKER, &code)?;
    let linked = Linked {
        key: parse_raw(&cfg.key)?,
        key_format: KeyFormat::from_u8(cfg.key_format)?,
        client_id: parse_uuid(&cfg.client_id)?,
        email,
    };
    on_own_thread(move || async move { Ok(l.lock().await.choose(number, &linked).await?) }).await
}

pub async fn link_deny(code: String) -> BridgeResult<()> {
    let l = held(&LINKER, &code)?;
    forget(&LINKER, &code);
    on_own_thread(move || async move { Ok(l.lock().await.deny().await?) }).await
}

/// Links this device with another's setup code: the number to choose there.
pub async fn join_start(code: String, device_name: String) -> BridgeResult<JoiningDto> {
    let parsed = LinkCode::parse(&code)?;
    on_own_thread(move || async move {
        let api = one_call_api(parsed.server());
        min_app::supported(&api).await?;
        let joiner = Joiner::start(api, &parsed, &device_name).await?;
        let to_show = JoiningDto {
            server: joiner.server().as_str().to_string(),
            number: joiner.number(),
        };
        hold(&JOINER, &code, joiner);
        Ok(to_show)
    })
    .await
}

/// `None` until the other device agreed; then the session and the key, once.
pub async fn join_poll(code: String) -> BridgeResult<Option<LinkedDto>> {
    let j = held(&JOINER, &code)?;
    on_own_thread(move || async move {
        let got = j.lock().await.poll().await?;
        if got.is_some() {
            forget(&JOINER, &code);
        }
        Ok(got.map(|(signed, linked)| LinkedDto {
            signed: signed.into(),
            key: linked.key.to_raw(),
            email: linked.email,
        }))
    })
    .await
}

/// Drops a pending rotation.
pub async fn rotate_abort(server: String, token: String, password: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.rotate_abort(&s, &password).await?) }).await
}

/// Commits the rotation `pending` (from `rotate_prepare`).
pub async fn rotate_commit(
    server: String,
    token: String,
    password: String,
    pending: PendingKeyDto,
) -> BridgeResult<CommittedDto> {
    let api = server_api(&server)?;
    let s = session(token)?;
    let pending = velvet_core::rotation::PendingKey::try_from(pending)?;
    on_own_thread(move || async move {
        Ok(velvet_core::rotation::commit(&api, &s, &password, &pending)
            .await
            .into())
    })
    .await
}

pub async fn delete_account(server: String, token: String, password: String) -> BridgeResult<()> {
    let api = server_api(&server)?;
    let s = session(token)?;
    on_own_thread(move || async move { Ok(api.delete_account(&s, &password).await?) }).await
}

/// A new encryption key: the 43-character raw form.
#[flutter_rust_bridge::frb(sync)]
pub fn new_key() -> String {
    EncryptionKey::generate().to_raw()
}

/// The 24 words of the raw key `raw`.
#[flutter_rust_bridge::frb(sync)]
pub fn key_words(raw: String) -> BridgeResult<String> {
    Ok(parse_raw(&raw)?.to_words())
}

/// A key typed or pasted: 24 words or the raw key.
#[flutter_rust_bridge::frb(sync)]
pub fn parse_key(text: String) -> BridgeResult<ParsedKeyDto> {
    let p = velvet_core::key::parse_key(&text)?;
    Ok(ParsedKeyDto {
        key: p.key.to_raw(),
    })
}

/// Taskwarrior's settings for the agent token `token` and the raw key `key`.
#[flutter_rust_bridge::frb(sync)]
pub fn taskwarrior_settings(
    server: String,
    token: String,
    client_id: String,
    key: String,
) -> BridgeResult<TaskwarriorSettingsDto> {
    let server = ServerUrl::parse(&server)?;
    let key = parse_raw(&key)?;
    Ok(velvet_core::taskwarrior::settings(&server, &session(token)?, &client_id, &key).into())
}

/// How guessable `password` is; `inputs` are words it shouldn't lean on
/// (the email and its local part).
#[flutter_rust_bridge::frb(sync)]
pub fn strength(password: String, inputs: Vec<String>) -> StrengthDto {
    let inputs: Vec<&str> = inputs.iter().map(String::as_str).collect();
    velvet_core::strength::check(&password, &inputs).into()
}

/// What the server holds for the session's account, through the session;
/// throws `not_subscribed`.
pub async fn probe_session(cfg: SessionConfigDto) -> BridgeResult<ServerProbeDto> {
    let c = session_config(cfg)?;
    on_own_thread(move || async move {
        let url = session_url(&c.server, &c.session);
        Ok(velvet_core::sync::probe(&url, c.sync.client_id)
            .await?
            .into())
    })
    .await
}

/// Whether the config's key opens the account's data; `wrong_key` if not.
pub async fn check_session_key(cfg: SessionConfigDto) -> BridgeResult<KeyFoundDto> {
    let c = session_config(cfg)?;
    on_own_thread(move || async move { Ok(velvet_core::sync::check_key(&c.sync).await?.into()) })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> SessionConfigDto {
        SessionConfigDto {
            server: "https://tasks.example.test/sync".into(),
            token: "T".repeat(43),
            client_id: uuid::Uuid::new_v4().to_string(),
            key: new_key(),
            key_format: 2,
        }
    }

    #[test]
    fn parse_key_forms() {
        let raw = new_key();
        let words = key_words(raw.clone()).unwrap();
        // Capitals, commas and a newline.
        let messy: String = words
            .split(' ')
            .enumerate()
            .map(|(i, w)| match i {
                3 => format!("{},", w.to_uppercase()),
                11 => format!("{w}\n"),
                _ => format!("{w} "),
            })
            .collect();
        assert_eq!(parse_key(messy).unwrap().key, raw);
        // Raw with a trailing `=`.
        assert_eq!(
            parse_key(format!("{raw}=")).unwrap(),
            ParsedKeyDto { key: raw.clone() }
        );
        // A setup code is refused with the core's message.
        let e = parse_key("velvettasks://pair?v=2".into()).unwrap_err();
        assert_eq!(e.kind, "invalid_input");
        assert!(e.message.contains("this is a setup code"), "{e}");
    }

    #[test]
    fn taskwarrior_settings_are_the_cores() {
        let key = new_key();
        let token = "t0kAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let s = taskwarrior_settings(
            "https://x.test/sync".into(),
            token.into(),
            "c1".into(),
            key.clone(),
        )
        .unwrap();
        assert_eq!(
            s,
            TaskwarriorSettingsDto {
                server_url: format!("https://x.test/sync/s/{token}/"),
                client_id: "c1".into(),
                encryption_secret: key.clone(),
            }
        );
        let dbg = format!("{s:?}");
        assert!(!dbg.contains(token) && !dbg.contains(&key), "{dbg}");
        let e = taskwarrior_settings(
            "https://x.test/sync".into(),
            "short".into(),
            "c1".into(),
            key,
        )
        .unwrap_err();
        assert_eq!(e.kind, "invalid_input");
    }

    #[test]
    fn strength_scores() {
        let s = strength("password1".into(), vec![]);
        assert!(s.score < 3, "{s:?}");
        assert!(s.warning.is_some(), "{s:?}");
        assert!(strength("vX9#qL2!mZ7$wR4@tK8%".into(), vec![]).score >= 3);
    }

    #[test]
    fn dtos_redact_secrets() {
        let c = cfg();
        let shown = format!("{c:?}");
        assert!(
            !shown.contains(&c.token) && !shown.contains(&c.key),
            "{shown}"
        );
        let s = SignedInDto {
            token: c.token.clone(),
            uid: None,
            client_id: c.client_id.clone(),
            key_format: 2,
        };
        assert!(!format!("{s:?}").contains(&c.token));
        let p = PendingKeyDto {
            client_id: c.client_id.clone(),
            old_client_id: c.client_id.clone(),
            key: c.key.clone(),
        };
        assert!(!format!("{p:?}").contains(&c.key));
        let t = NewTokenDto {
            token: c.token.clone(),
            id: 1,
        };
        assert!(!format!("{t:?}").contains(&c.token));
        let l = LinkedDto {
            signed: s,
            key: c.key.clone(),
            email: "a@b.test".into(),
        };
        let shown = format!("{l:?}");
        assert!(!shown.contains(&c.token) && !shown.contains(&c.key));
        let parsed = parse_key(c.key.clone()).unwrap();
        assert!(!format!("{parsed:?}").contains(&c.key));
        // A pending key converts to the core's and back.
        let core: velvet_core::rotation::PendingKey = p.clone().try_into().unwrap();
        assert_eq!(PendingKeyDto::from(core), p);
        // Only the raw form: a pending key is never typed in.
        let words = PendingKeyDto {
            key: key_words(c.key.clone()).unwrap(),
            ..p.clone()
        };
        let refused: BridgeResult<velvet_core::rotation::PendingKey> = words.try_into();
        assert_eq!(refused.unwrap_err().kind, "invalid_input");
    }

    #[test]
    fn bad_session_config_names_no_value() {
        let cases = [
            SessionConfigDto {
                server: "nope-server".into(),
                ..cfg()
            },
            SessionConfigDto {
                token: "short-token-value".into(),
                ..cfg()
            },
            SessionConfigDto {
                client_id: "not-a-uuid-value".into(),
                ..cfg()
            },
            SessionConfigDto {
                key: "not-a-key-value".into(),
                ..cfg()
            },
            SessionConfigDto {
                key_format: 9,
                ..cfg()
            },
        ];
        for c in cases {
            let shown = format!("{c:?}");
            let Err(e) = session_config(c.clone()) else {
                panic!("accepted {shown}");
            };
            assert_eq!(e.kind, "invalid_input", "{shown}");
            for value in [&c.server, &c.token, &c.client_id, &c.key] {
                assert!(!e.message.contains(value.as_str()), "{e} names {shown}");
            }
        }
        // And through a bridge function.
        let bad_token = futures::executor::block_on(me(
            "https://tasks.example.test".into(),
            "short-token-value".into(),
            "UTC".into(),
        ))
        .unwrap_err();
        assert_eq!(bad_token.kind, "invalid_input");
        assert!(!bad_token.message.contains("short-token-value"));
    }
}
