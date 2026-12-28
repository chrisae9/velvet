//! What happens after the time an account paid for: sync is read-only, then
//! off, then the server's copy of the tasks is deleted. The account and the
//! tasks on the devices always stay.
//!
//! The stage is worked out from the paid date at each request ([`stage`]), so
//! a renewal counts at once. The hourly sweep ([`sweep`]) sends the emails and
//! deletes. Before each of those it asks Stripe again, and without an answer
//! it does nothing.
//!
//! A copy is deleted only when the email about it went out a week before, the
//! day it named is over everywhere, and Stripe shows the subscription as ended.
//! A deletion that fails is not noted for `retry_purges`, which knows nothing of
//! renewals: the next sweep starts over, with Stripe's answer of that hour.

use tracing::{info, warn};

use super::{DAY_MS, Failed, Service, ask, has_ended, is_running, lock, subscriptions, text};
use crate::AppState;
use crate::accounts::db::{Account, Billing, DbError};
use crate::accounts::rotation::{has_versions, lock_account, purge_synced};
use crate::config::StripeConfig;

const HOUR_MS: i64 = 60 * 60 * 1000;

/// Whether an account may sync, as far as paying goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// It never had a subscription.
    Never,
    On,
    ReadOnly,
    Off,
}

impl Stage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Stage::Never => "never",
            Stage::On => "on",
            Stage::ReadOnly => "read_only",
            Stage::Off => "off",
        }
    }
}

/// When the UTC day of `ms` is over everywhere. People are only told the day,
/// so what happens on it waits until then.
fn day_over(ms: i64) -> i64 {
    (ms.div_euclid(DAY_MS) + 1) * DAY_MS + 12 * HOUR_MS
}

/// When the stages after a paid date start. The last two are days ([`day_over`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Times {
    pub(crate) read_only: i64,
    pub(crate) sync_off: i64,
    pub(crate) delete: i64,
}

pub(crate) fn times(cfg: &StripeConfig, b: &Billing) -> Option<Times> {
    let read_only = b.paid_until_ms? + i64::from(cfg.grace_hours) * HOUR_MS;
    Some(Times {
        read_only,
        sync_off: read_only + i64::from(cfg.sync_off_days) * DAY_MS,
        delete: read_only + i64::from(cfg.delete_days) * DAY_MS,
    })
}

pub(crate) fn stage(cfg: &StripeConfig, b: &Billing, now_ms: i64) -> Stage {
    match times(cfg, b) {
        None => Stage::Never,
        Some(t) if now_ms < t.read_only => Stage::On,
        Some(t) if now_ms < day_over(t.sync_off) => Stage::ReadOnly,
        Some(_) => Stage::Off,
    }
}

/// An email about a subscription. Each is sent once per paid date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    YearlyReminder,
    ReadOnly,
    SyncOffSoon,
    SyncOff,
    DeleteSoon,
    Deleted,
}

impl Notice {
    /// Its name in `billing_notices`.
    fn as_str(self) -> &'static str {
        match self {
            Notice::YearlyReminder => "yearly_reminder",
            Notice::ReadOnly => "read_only",
            Notice::SyncOffSoon => "sync_off_soon",
            Notice::SyncOff => "sync_off",
            Notice::DeleteSoon => "delete_soon",
            Notice::Deleted => "deleted",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Send(Notice),
    Delete,
}

/// What is due for `account` now, if anything.
async fn due(
    state: &AppState,
    cfg: &StripeConfig,
    account: &Account,
) -> Result<Option<Step>, DbError> {
    let b = &account.billing;
    let (Some(paid), Some(t)) = (b.paid_until_ms, times(cfg, b)) else {
        return Ok(None);
    };
    let now = state.now_ms();
    let warn_ms = i64::from(cfg.warn_days) * DAY_MS;
    let sent = |n: Notice| state.db.billing_notice(account.id, n.as_str(), paid);
    let once = async |n: Notice| Ok(sent(n).await?.is_none().then_some(Step::Send(n)));

    if now < t.read_only {
        let renews = b.status.as_deref() == Some("active") && !b.ends && !b.free;
        let near = now >= paid - i64::from(cfg.yearly_reminder_days) * DAY_MS && now < paid;
        if renews && near && b.interval.as_deref() == Some("year") {
            return once(Notice::YearlyReminder).await;
        }
        return Ok(None);
    }
    if account.data_deleted_ms.is_some_and(|at| at > paid) {
        return once(Notice::Deleted).await;
    }
    if now < t.sync_off - warn_ms {
        return once(Notice::ReadOnly).await;
    }
    if now < day_over(t.sync_off) {
        // Not once the day it names has passed.
        if now >= day_over(t.sync_off) - 12 * HOUR_MS {
            return Ok(None);
        }
        return once(Notice::SyncOffSoon).await;
    }
    if now < t.delete - warn_ms {
        return once(Notice::SyncOff).await;
    }
    // Stripe may still collect for it. The email waits too, so that it always
    // comes a week before.
    if b.status.as_deref().is_some_and(is_running) {
        return Ok(None);
    }
    match sent(Notice::DeleteSoon).await? {
        Some(named) if now >= day_over(t.delete.max(named)) => Ok(Some(Step::Delete)),
        Some(_) => Ok(None),
        // Without a copy on the server there is nothing to say.
        None => {
            let kept = has_versions(state, account.client_id).await;
            let kept = kept.map_err(|_| DbError::Other("the sync database failed".into()))?;
            Ok(kept.then_some(Step::Send(Notice::DeleteSoon)))
        }
    }
}

/// The days sync stops and the copy is deleted, as the emails name them.
pub(super) async fn days(
    state: &AppState,
    cfg: &StripeConfig,
    account: &Account,
) -> Result<Option<(String, String)>, DbError> {
    let b = &account.billing;
    let (Some(paid), Some(t)) = (b.paid_until_ms, times(cfg, b)) else {
        return Ok(None);
    };
    let soon = Notice::DeleteSoon.as_str();
    let named = state.db.billing_notice(account.id, soon, paid).await?;
    let delete = t.delete.max(named.unwrap_or(t.delete));
    Ok(Some((text::iso_day(t.sync_off), text::iso_day(delete))))
}

/// Sends what is due and deletes what is due, for every account.
pub(crate) async fn sweep(state: &AppState, service: &Service) -> Result<(), Failed> {
    for account in state.db.billing_due(i64::MAX).await? {
        if account.disabled || due(state, &service.cfg, &account).await?.is_none() {
            continue;
        }
        match step(state, service, &account).await {
            Ok(()) => {}
            Err(Failed::Stripe(e)) if e.is_general() => return Err(Failed::Stripe(e)),
            Err(e) => {
                warn!(account = account.id, error = %e, "billing: a notice or deletion failed");
            }
        }
    }
    Ok(())
}

/// Does what is due for `account` by Stripe's word of now. Holds the billing
/// lock to the end, so a renewal that comes in meanwhile is handled after it.
async fn step(state: &AppState, service: &Service, account: &Account) -> Result<(), Failed> {
    let Some((_guard, account)) = lock(state, service, account).await? else {
        return Ok(());
    };
    let account = ask(state, service, account).await?;
    match due(state, &service.cfg, &account).await? {
        None => Ok(()),
        Some(Step::Send(notice)) => send(state, service, &account, notice).await,
        Some(Step::Delete) => {
            // `ask` keeps the last answer when Stripe lists nothing. That isn't
            // enough here.
            let customer = account.billing.customer.as_deref().unwrap_or_default();
            if !has_ended(&subscriptions(service, customer).await?, &account.billing) {
                warn!(
                    account = account.id,
                    "billing: Stripe doesn't show the subscription as ended; nothing deleted"
                );
                return Ok(());
            }
            delete(state, &account).await?;
            let deleted_ms = Some(state.now_ms());
            let account = Account {
                data_deleted_ms: deleted_ms,
                ..account
            };
            send(state, service, &account, Notice::Deleted).await
        }
    }
}

/// Deletes the server's copy of the account's tasks. The account keeps its
/// client id: its devices see that this is their own account, emptied, and
/// upload again after a renewal.
async fn delete(state: &AppState, account: &Account) -> Result<(), Failed> {
    let failed = |_| DbError::Other("deleting the synced copy failed".into());
    let _writes = lock_account(state, account.id).await.map_err(failed)?;
    purge_synced(state, account.id).await.map_err(failed)?;
    state
        .db
        .set_data_deleted(account.id, state.now_ms())
        .await?;
    info!(
        account = account.id,
        "billing: the synced copy of a lapsed account was deleted"
    );
    Ok(())
}

/// Sends `notice` and records it. One that can't be sent is tried again by the
/// next sweep.
async fn send(
    state: &AppState,
    service: &Service,
    account: &Account,
    notice: Notice,
) -> Result<(), Failed> {
    let b = &account.billing;
    let (Some(paid), Some(mut t), Some(mailer)) =
        (b.paid_until_ms, times(&service.cfg, b), &state.mailer)
    else {
        return Ok(());
    };
    let now = state.now_ms();
    // The email always comes this long before, however late it is.
    t.delete = t
        .delete
        .max(now + i64::from(service.cfg.warn_days) * DAY_MS);
    let (subject, body) = text::notice_mail(&service.cfg, &state.cfg.web_url, notice, b, t);
    if let Err(e) = mailer.send(&account.email, subject, &body).await {
        let e = crate::redact_recipient(&format!("{e:#}"), &account.email);
        warn!(account = account.id, error = %e, "billing: sending a notice failed");
        return Ok(());
    }
    let named = match notice {
        Notice::YearlyReminder => Some(paid),
        Notice::ReadOnly | Notice::SyncOffSoon => Some(t.sync_off),
        Notice::SyncOff | Notice::DeleteSoon => Some(t.delete),
        Notice::Deleted => None,
    };
    let text = format!("{subject}\n\n{body}");
    state
        .db
        .add_billing_notice(account.id, notice.as_str(), paid, named, text, now)
        .await?;
    Ok(())
}
