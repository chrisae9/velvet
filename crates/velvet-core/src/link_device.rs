//! Linking a device, step by step, over the account API: what an app calls
//! while its screens are up. [`Linker`] is the signed-in device's side,
//! [`Joiner`] the new one's; [`crate::linking`] is the channel between them.
//!
//! Both are polled every [`POLL`]. Without an answer (no connection, a server
//! that is restarting) a poll says what the one before did; an error ends the
//! pairing.

use std::time::Duration;

use serde::Serialize;

use crate::account::{AccountApi, Http, SignedIn};
use crate::error::{Result, VelvetError};
use crate::linking::{Join, LinkCode, Linked, Offer};
use crate::sync::{ServerUrl, Session};

/// How often to ask.
pub const POLL: Duration = Duration::from_secs(2);

/// Whether to ask again after `e`: no connection, a server that is
/// restarting, or too many requests.
fn goes_on(e: &VelvetError) -> bool {
    match e {
        VelvetError::SyncUnreachable(_) => true,
        VelvetError::Account { status, .. } => *status == 429 || *status >= 500,
        _ => false,
    }
}

fn ended(status: u16, code: &str, message: &str) -> VelvetError {
    VelvetError::Account {
        status,
        code: code.into(),
        message: message.into(),
    }
}

/// How a pairing ended, for either side; `denied` is that side's words.
fn end(state: &str, denied: &str) -> VelvetError {
    match state {
        "denied" => ended(403, "pairing_denied", denied),
        "key_changed" => ended(
            409,
            "key_changed",
            "The encryption key was replaced meanwhile. Make a new code.",
        ),
        _ => ended(
            404,
            "pairing_gone",
            "This setup code has expired. Make a new one.",
        ),
    }
}

/// What the signed-in device shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
pub enum LinkState {
    /// The code: no device has used it yet.
    Open,
    /// A device has: its name, in its own words, and the numbers to choose from.
    Asks {
        device_name: String,
        numbers: [u8; 3],
    },
    /// The right number was chosen; the device is signing in.
    Linking,
    Linked,
}

struct Approval {
    message: String,
    device_name: String,
    client_id: uuid::Uuid,
}

/// The signed-in device's side.
pub struct Linker<H: Http> {
    api: AccountApi<H>,
    session: Session,
    code: LinkCode,
    offer: Option<Offer>,
    /// Kept, to send it again if its answer got lost.
    approval: Option<Approval>,
    last: LinkState,
    /// The wrong number was chosen: nothing but its end is left.
    wrong: bool,
}

fn wrong_number() -> VelvetError {
    ended(
        403,
        "wrong_number",
        "That's not the number on the new device, so it wasn't linked. Make a new code to try again.",
    )
}

impl<H: Http> Linker<H> {
    pub async fn start(api: AccountApi<H>, session: Session) -> Result<Linker<H>> {
        let id = api.pair(&session).await?;
        let code = LinkCode::new(&api.server, &id);
        Ok(Linker {
            api,
            session,
            code,
            offer: None,
            approval: None,
            last: LinkState::Open,
            wrong: false,
        })
    }

    /// The code's text, for the QR code too. It holds a secret.
    pub fn code(&self) -> String {
        self.code.link()
    }

    pub async fn poll(&mut self) -> Result<LinkState> {
        if self.wrong {
            let _ = self.deny().await;
            return Err(wrong_number());
        }
        match self.ask().await {
            Ok(state) => self.last = state,
            Err(e) if goes_on(&e) => {}
            Err(e) => return Err(e),
        }
        Ok(self.last.clone())
    }

    async fn ask(&mut self) -> Result<LinkState> {
        let (state, message) = self.api.pair_status(&self.session, self.code.id()).await?;
        match state.as_str() {
            "open" => Ok(LinkState::Open),
            "joined" if self.approval.is_some() => {
                self.send_approval().await?;
                Ok(LinkState::Linking)
            }
            "joined" => {
                if self.offer.is_none() {
                    self.offer = Offer::read(&self.code, message.as_deref().unwrap_or_default());
                }
                let Some(offer) = &self.offer else {
                    // Someone who has the pairing's id but not its secret.
                    self.deny().await?;
                    return Err(ended(
                        400,
                        "pairing_broken",
                        "Couldn't link this device. Make a new code.",
                    ));
                };
                Ok(LinkState::Asks {
                    device_name: offer.device_name().to_string(),
                    numbers: offer.choices(),
                })
            }
            "approved" => Ok(LinkState::Linking),
            "linked" => Ok(LinkState::Linked),
            other => Err(end(
                other,
                "The device wasn't linked. Make a new code to try again.",
            )),
        }
    }

    /// The person chose `number`; the wrong one ends the pairing.
    pub async fn choose(&mut self, number: u8, linked: &Linked) -> Result<()> {
        if self.wrong {
            return Err(wrong_number());
        }
        if self.approval.is_none() {
            let Some(offer) = self.offer.take() else {
                return Err(VelvetError::InvalidInput("no device is asking".into()));
            };
            let device_name = offer.device_name().to_string();
            let Some(message) = offer.accept(number, linked) else {
                // Final, even if the server doesn't hear it.
                self.wrong = true;
                let _ = self.deny().await;
                return Err(wrong_number());
            };
            self.approval = Some(Approval {
                message,
                device_name,
                client_id: linked.client_id,
            });
            self.last = LinkState::Linking;
        }
        match self.send_approval().await {
            // The next poll sends it again.
            Err(e) if goes_on(&e) => Ok(()),
            r => r,
        }
    }

    async fn send_approval(&self) -> Result<()> {
        let a = self.approval.as_ref().expect("the caller has one");
        self.api
            .pair_approve(
                &self.session,
                self.code.id(),
                &a.message,
                &a.device_name,
                a.client_id,
            )
            .await
    }

    pub async fn deny(&self) -> Result<()> {
        self.api.pair_deny(&self.session, self.code.id()).await
    }
}

/// The new device's side.
pub struct Joiner<H: Http> {
    api: AccountApi<H>,
    /// `None` once the answer came.
    join: Option<Join>,
    number: u8,
    wait_token: String,
}

impl<H: Http> Joiner<H> {
    /// `api` is for `code`'s server.
    pub async fn start(
        api: AccountApi<H>,
        code: &LinkCode,
        device_name: &str,
    ) -> Result<Joiner<H>> {
        let (join, message) = Join::start(code, device_name);
        let wait_token = api.pair_join(code.id(), &message).await?;
        Ok(Joiner {
            api,
            number: join.number(),
            join: Some(join),
            wait_token,
        })
    }

    pub fn server(&self) -> &ServerUrl {
        &self.api.server
    }

    /// To choose on the other device.
    pub fn number(&self) -> u8 {
        self.number
    }

    /// `None` while the other device hasn't agreed. Once it has, this ends.
    pub async fn poll(&mut self) -> Result<Option<(SignedIn, Linked)>> {
        let (state, picked_up) = match self.api.pair_wait(&self.wait_token).await {
            Err(e) if goes_on(&e) => return Ok(None),
            r => r?,
        };
        let Some((signed, message)) = picked_up else {
            return match state.as_str() {
                "open" | "joined" | "approved" => Ok(None),
                other => Err(end(other, "Your other device didn't link this one.")),
            };
        };
        let join = self.join.take().ok_or_else(|| end("expired", ""))?;
        let linked = join.finish(&message);
        match linked {
            // The key opens what this session syncs.
            Ok(l) if l.client_id == signed.client_id && l.key_format == signed.key_format => {
                Ok(Some((signed, l)))
            }
            other => {
                let _ = self.api.logout(&signed.session).await;
                Err(other.err().unwrap_or_else(|| end("key_changed", "")))
            }
        }
    }
}
