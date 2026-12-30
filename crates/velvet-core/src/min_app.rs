//! The oldest app a server supports: below it, an app doesn't sync until it is
//! updated. The app checks itself, so this keeps old apps from harm; it
//! doesn't keep anyone out.

use crate::account::{AccountApi, Http};
use crate::error::{Result, VelvetError};
use serde::{Deserialize, Serialize};

/// The version of the app this is built into. Compiled in: an Android
/// background sync can't ask the system for it.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// How long an answer counts.
const KEEP_MS: i64 = 60 * 60 * 1000;

/// What a server last said. The app stores it, so a background sync knows it
/// too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct MinApp {
    pub server: String,
    /// `None` from a server that names no minimum.
    pub min: Option<String>,
    #[cfg_attr(feature = "ts", ts(type = "number"))]
    pub asked_ms: i64,
}

impl MinApp {
    /// For an app that stores text.
    pub fn to_text(&self) -> String {
        serde_json::json!(self).to_string()
    }

    /// `None` for anything [`MinApp::to_text`] didn't write.
    pub fn from_text(text: &str) -> Option<MinApp> {
        serde_json::from_str(text).ok()
    }
}

/// The answer of [`check`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub struct AppCheck {
    /// To store for the next check.
    pub known: Option<MinApp>,
    pub too_old: bool,
}

/// Whether the version `app` is below `min`. Only the three numbers count, and
/// one that can't be read is never too old: a mistake here stops every sync.
pub fn too_old(app: &str, min: &str) -> bool {
    match (numbers(app), numbers(min)) {
        (Some(app), Some(min)) => app < min,
        _ => false,
    }
}

fn numbers(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split(['-', '+']).next()?.split('.');
    let mut next = || parts.next()?.parse().ok();
    let out = [next()?, next()?, next()?];
    parts.next().is_none().then_some(out)
}

/// Fails with `UpdateRequired` when the server has dropped this version: for a
/// sign-in, before it sends anything. A server that can't be asked doesn't stop
/// it here.
pub async fn supported<H: Http>(api: &AccountApi<H>) -> Result<()> {
    if check(api, None, 0, false).await?.too_old {
        return Err(VelvetError::UpdateRequired);
    }
    Ok(())
}

/// Whether this app is too old for the server. Asks it
/// when `known` is over an hour old, with `again` (a sync just failed), and
/// always before saying yes: the server may have been put back.
///
/// Fails only when `known` says too old and the server can't be asked: then
/// the app doesn't sync, and shows that error. Any other failed question says
/// no, so it never holds up a sync.
pub async fn check<H: Http>(
    api: &AccountApi<H>,
    known: Option<MinApp>,
    now_ms: i64,
    again: bool,
) -> Result<AppCheck> {
    check_as(APP_VERSION, api, known, now_ms, again).await
}

async fn check_as<H: Http>(
    app: &str,
    api: &AccountApi<H>,
    known: Option<MinApp>,
    now_ms: i64,
    again: bool,
) -> Result<AppCheck> {
    let server = api.server().as_str();
    let known = known.filter(|k| k.server == server);
    let old = |k: &MinApp| k.min.as_deref().is_some_and(|min| too_old(app, min));
    let was_old = known.as_ref().is_some_and(old);
    let fresh = known
        .as_ref()
        .is_some_and(|k| (0..KEEP_MS).contains(&(now_ms - k.asked_ms)));
    if fresh && !again && !was_old {
        return Ok(AppCheck {
            known,
            too_old: false,
        });
    }
    match api.info().await {
        Ok(info) => {
            let now = MinApp {
                server: server.to_string(),
                min: info.min_app,
                asked_ms: now_ms,
            };
            Ok(AppCheck {
                too_old: old(&now),
                known: Some(now),
            })
        }
        Err(e) if was_old => Err(e),
        Err(_) => Ok(AppCheck {
            known,
            too_old: false,
        }),
    }
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;
    use crate::account::{HttpRequest, HttpResponse};
    use crate::sync::ServerUrl;
    use std::cell::Cell;

    const URL: &str = "http://h.example/sync";
    const NOW: i64 = 10 * KEEP_MS;

    /// One left behind would be too old for a server that names the new one.
    #[test]
    fn every_part_has_the_apps_version() {
        let read = |path: &str| {
            let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../");
            std::fs::read_to_string(format!("{root}{path}")).unwrap()
        };
        let pubspec = read("apps/mobile/pubspec.yaml");
        let app = pubspec.lines().find_map(|l| l.strip_prefix("version: "));
        assert_eq!(app.unwrap().split('+').next(), Some(APP_VERSION));
        for name in ["velvet-cli", "velvet-server"] {
            let manifest = read(&format!("crates/{name}/Cargo.toml"));
            let line = format!("version = \"{APP_VERSION}\"");
            assert!(manifest.lines().any(|l| l == line), "{name}");
        }
    }

    #[test]
    fn only_a_lower_version_is_too_old() {
        for (app, min, old) in [
            ("0.16.0", "0.16.0", false),
            ("0.15.9", "0.16.0", true),
            ("0.9.0", "0.16.0", true),
            ("0.17.0", "0.16.0", false),
            ("1.0.0", "0.16.0", false),
            ("0.16.0", "0.16.1", true),
            ("0.16.0-rc.1", "0.16.0", false),
            ("0.16.0+22", "0.16.0", false),
            // Not a version: never too old.
            ("dev", "0.16.0", false),
            ("0.1.0", "soon", false),
            ("0.1", "0.16.0", false),
            ("0.1.0.0", "0.16.0", false),
            ("", "", false),
        ] {
            assert_eq!(too_old(app, min), old, "{app} {min}");
        }
    }

    /// Names `min`; `down`: doesn't answer.
    struct Server {
        min: Option<&'static str>,
        down: bool,
        asked: Cell<u32>,
    }

    #[async_trait::async_trait(?Send)]
    impl Http for &Server {
        async fn call(&self, req: HttpRequest) -> Result<HttpResponse> {
            assert_eq!(req.url, format!("{URL}/account/api/info"));
            assert_eq!(req.bearer, None);
            self.asked.set(self.asked.get() + 1);
            if self.down {
                return Err(VelvetError::SyncUnreachable("no".into()));
            }
            let mut info = serde_json::json!({
                "signup": "open", "smtp": false, "email_confirmation": false, "version": "0.17.0",
            });
            if let Some(min) = self.min {
                info["min_app"] = min.into();
            }
            Ok(HttpResponse {
                status: 200,
                body: info.to_string().into_bytes(),
                retry_after: None,
            })
        }
    }

    fn known(min: Option<&str>, asked_ms: i64) -> Option<MinApp> {
        Some(MinApp {
            server: URL.into(),
            min: min.map(str::to_string),
            asked_ms,
        })
    }

    /// The check of 0.16.0 at [`NOW`], and how often it asked.
    async fn run(
        min: Option<&'static str>,
        down: bool,
        known: Option<MinApp>,
        again: bool,
    ) -> (Result<AppCheck>, u32) {
        let server = Server {
            min,
            down,
            asked: Cell::new(0),
        };
        let api = AccountApi::new(ServerUrl::parse(URL).unwrap(), &server);
        let out = check_as("0.16.0", &api, known, NOW, again).await;
        (out, server.asked.get())
    }

    #[test]
    fn stored_as_text() {
        for k in [known(None, 1), known(Some("0.16.0"), NOW)] {
            assert_eq!(MinApp::from_text(&k.as_ref().unwrap().to_text()), k);
        }
        assert_eq!(MinApp::from_text("0.16.0"), None);
    }

    #[tokio::test]
    async fn asks_once_an_hour_and_after_a_failure() {
        let ok = Some("0.16.0");
        for (had, again, asks) in [
            (None, false, 1),
            (known(ok, NOW), false, 0),
            (known(ok, NOW - KEEP_MS + 1), false, 0),
            (known(ok, NOW - KEEP_MS), false, 1),
            // The clock was set back.
            (known(ok, NOW + 1), false, 1),
            (known(ok, NOW), true, 1),
            (known(None, NOW), false, 0),
        ] {
            let said = format!("{had:?} {again}");
            let (out, asked) = run(ok, false, had, again).await;
            assert!(!out.unwrap().too_old, "{said}");
            assert_eq!(asked, asks, "{said}");
        }
    }

    #[tokio::test]
    async fn another_servers_answer_does_not_count() {
        let mut other = known(Some("9.0.0"), NOW);
        other.as_mut().unwrap().server = "http://other.example/sync".into();
        let (out, asked) = run(None, false, other, false).await;
        assert_eq!(
            out.unwrap(),
            AppCheck {
                known: known(None, NOW),
                too_old: false
            }
        );
        assert_eq!(asked, 1);
    }

    #[tokio::test]
    async fn too_old_is_asked_again_every_time() {
        let (out, _) = run(Some("0.17.0"), false, None, false).await;
        let out = out.unwrap();
        assert!(out.too_old);
        let (still, asked) = run(Some("0.17.0"), false, out.known.clone(), false).await;
        assert!(still.unwrap().too_old);
        assert_eq!(asked, 1);
        // The server was put back: syncing goes on at once.
        let (back, _) = run(Some("0.16.0"), false, out.known, false).await;
        assert!(!back.unwrap().too_old);
    }

    #[tokio::test]
    async fn a_server_that_does_not_answer() {
        // Nothing says too old: the sync goes on, and what was known stays.
        for had in [None, known(Some("0.16.0"), 0)] {
            let (out, _) = run(None, true, had.clone(), true).await;
            assert_eq!(
                out.unwrap(),
                AppCheck {
                    known: had,
                    too_old: false
                }
            );
        }
        let (out, _) = run(None, true, known(Some("0.17.0"), NOW), false).await;
        assert!(matches!(out, Err(VelvetError::SyncUnreachable(_))));
    }
}
