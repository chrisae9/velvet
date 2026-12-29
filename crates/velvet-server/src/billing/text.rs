//! Every sentence people read about billing, with its day counts and
//! addresses from the settings ([`StripeConfig`]). The apps show
//! [`delete_warning`] and [`sync_message`] as they are, so a change here needs no new app version.
//!
//! The website says the same in its terms and refund policy
//! (`apps/site/src/policy.ts`): change both together.

use chrono::{DateTime, Utc};

use super::is_running;
use super::lapse::{Notice, Stage, Times};
use crate::accounts::db::Billing;
use crate::config::StripeConfig;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What deleting the account means for its subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Deletion {
    /// It is in the free trial.
    Trial,
    /// Nothing was ever paid.
    Unpaid,
    /// The first payment can still be refunded, until this time.
    Refundable(i64),
    /// It could be until this time.
    TooLate(i64),
}

/// `None` when there is nothing to say: no running subscription, or a free one.
pub(crate) fn deletion(cfg: &StripeConfig, b: &Billing, now_ms: i64) -> Option<Deletion> {
    let status = b.status.as_deref().filter(|s| is_running(s) && !b.free)?;
    if status == "trialing" {
        return Some(Deletion::Trial);
    }
    let Some(paid) = b.first_paid_ms else {
        return Some(Deletion::Unpaid);
    };
    // To the end of the last day, since people only see the date.
    let last_day = (paid + i64::from(cfg.refund_days) * DAY_MS).div_euclid(DAY_MS);
    let until = (last_day + 1) * DAY_MS - 1;
    Some(if now_ms <= until {
        Deletion::Refundable(until)
    } else {
        Deletion::TooLate(until)
    })
}

/// Shown before the account is deleted, after what happens to the tasks.
pub(crate) fn delete_warning(cfg: &StripeConfig, what: Deletion) -> String {
    let support = &cfg.support_email;
    match what {
        Deletion::Trial => "This also ends your free trial. You won't be charged.".into(),
        Deletion::Unpaid => "This also cancels your subscription now.".into(),
        Deletion::Refundable(until) => format!(
            "This also cancels your subscription now. To get your first payment back, \
             email {support} by {}.",
            date(until)
        ),
        Deletion::TooLate(_) => {
            "This also cancels your subscription now. The time left isn't refunded.".into()
        }
    }
}

/// Subject and body of the email after the account is deleted.
pub(crate) fn deleted_mail(cfg: &StripeConfig, what: Deletion) -> (&'static str, String) {
    let support = &cfg.support_email;
    let money = match what {
        Deletion::Trial => "Your free trial has ended, and you won't be charged.".to_string(),
        Deletion::Unpaid => {
            "Your subscription is cancelled, and you won't be charged again.".to_string()
        }
        Deletion::Refundable(until) => format!(
            "Your subscription is cancelled, and you won't be charged again. You can still get \
             your first payment back: email {support} from this address by {}.",
            date(until)
        ),
        Deletion::TooLate(until) => format!(
            "Your subscription is cancelled, and you won't be charged again. The {} day refund \
             window ended on {}, so the remaining time will not be refunded.",
            cfg.refund_days,
            date(until)
        ),
    };
    let policy = policy_line(cfg);
    (
        "Your Velvet account is deleted",
        format!(
            "Your Velvet account and the server's copy of your tasks are deleted. Your devices \
             keep their tasks.\n\n{money}\n\n{policy}Questions: {support}\n"
        ),
    )
}

fn policy_line(cfg: &StripeConfig) -> String {
    match &cfg.refund_policy_url {
        Some(url) => format!("Refund policy: {url}\n"),
        None => String::new(),
    }
}

/// What someone sent with the refund page. In law it withdraws from the contract.
pub(crate) struct Withdrawal<'a> {
    /// From [`plain_name`].
    pub(crate) name: &'a str,
    pub(crate) email: &'a str,
    pub(crate) at_ms: i64,
}

impl Withdrawal<'_> {
    fn statement(&self) -> String {
        format!(
            "Cancel my Velvet Tasks Sync subscription and refund my payment.\n\nName: {}\nSent: {}\n",
            self.name,
            date_time(self.at_ms)
        )
    }
}

/// Subject and body of the receipt for a withdrawal. It leaves out the address
/// it goes to: that was typed in too, and can look like a link.
pub(crate) fn withdrawal_receipt(cfg: &StripeConfig, w: &Withdrawal<'_>) -> (&'static str, String) {
    (
        "Your Velvet refund request",
        format!(
            "We got your refund request. We'll reply to this address soon.\n\n{}\n{}If this \
             wasn't you, or you have a question, email {}.\n",
            w.statement(),
            policy_line(cfg),
            cfg.support_email
        ),
    )
}

/// Subject and body of the withdrawal as support gets it. The address isn't
/// proven to be the sender's.
pub(crate) fn withdrawal_notice(w: &Withdrawal<'_>) -> (&'static str, String) {
    (
        "Refund request for a Velvet subscription",
        format!(
            "{}Account: {}\n\nThe address was typed in and isn't confirmed. Reply to it and wait \
             for an answer, then refund the last payment in full in Stripe, which also cancels \
             the subscription. In a free trial there is nothing to refund: cancel it. The \
             request counts from the time above.\n",
            w.statement(),
            w.email
        ),
    )
}

/// `name` with only what names are made of: anyone can have the receipt sent to
/// any address, so it must not carry a link or a message of theirs.
pub(crate) fn plain_name(name: &str) -> String {
    let mut plain = String::new();
    for c in name.chars().take(MAX_NAME) {
        match c {
            // "example.com" would become a link.
            '.' => plain.push_str(". "),
            '\'' | '\u{2019}' | '-' => plain.push(c),
            c if c.is_alphabetic() || is_mark(c) => plain.push(c),
            _ => plain.push(' '),
        }
    }
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The longest name kept, in characters.
const MAX_NAME: usize = 60;

/// Accents, and signs of Indic scripts, that are characters of their own.
fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{900}'..='\u{dff}')
}

/// Shown in the apps while sync doesn't work fully.
pub(crate) fn sync_message(stage: Stage) -> Option<&'static str> {
    match stage {
        Stage::On => None,
        Stage::Never => Some("Subscribe to sync your tasks between devices."),
        Stage::ReadOnly | Stage::Off => {
            Some("Sync is paused. Changes stay on this device until you renew.")
        }
    }
}

/// Subject and body of the email `notice`.
pub(crate) fn notice_mail(
    cfg: &StripeConfig,
    web_url: &str,
    notice: Notice,
    b: &Billing,
    t: Times,
) -> (&'static str, String) {
    let link = format!("{web_url}/#/billing");
    let paid_until = date(b.paid_until_ms.unwrap_or_default());
    let (off, delete) = (date(t.sync_off), date(t.delete));
    let why = match b.status.as_deref() {
        Some(s) if is_running(s) => "Your last payment didn't go through",
        _ if b.first_paid_ms.is_none() && b.trial_used => "Your free trial has ended",
        _ => "Your subscription has ended",
    };
    let (subject, text) = match notice {
        Notice::YearlyReminder => (
            "Your Velvet subscription renews soon",
            format!(
                "Your yearly subscription renews on {paid_until}, and you'll be charged then.\n\n\
                 To see the price, change your plan or cancel: {link}"
            ),
        ),
        Notice::ReadOnly => (
            "Velvet sync is paused",
            format!(
                "{why}, so new changes no longer sync between your devices. Your tasks stay on \
                 each device, and you can keep using them.\n\n\
                 Renew by {off} to keep sync from stopping completely: {link}"
            ),
        ),
        Notice::SyncOffSoon => (
            "Velvet sync stops soon",
            format!(
                "Your devices stop syncing completely on {off}. Your tasks stay on each \
                 device.\n\nTo keep syncing, renew: {link}"
            ),
        ),
        Notice::SyncOff => (
            "Velvet sync has stopped",
            format!(
                "Your devices no longer sync. Your tasks stay on each device.\n\n\
                 We keep the server's copy of your tasks until {delete}. To sync again, renew: \
                 {link}"
            ),
        ),
        Notice::DeleteSoon => (
            "Your synced tasks will be deleted soon",
            format!(
                "We delete the server's copy of your tasks on {delete}. The tasks on your devices \
                 stay.\n\nIf you no longer have a device with your tasks, renew before then to \
                 get them back: {link}"
            ),
        ),
        Notice::Deleted => (
            "Your synced tasks are deleted",
            format!(
                "We deleted the server's copy of your tasks. The tasks on your devices stay, and \
                 so does your account.\n\n\
                 If you renew, your devices upload their tasks again: {link}"
            ),
        ),
    };
    let support = &cfg.support_email;
    (subject, format!("{text}\n\nQuestions: {support}\n"))
}

/// `2027-01-11`, in UTC: the day the emails name, for the apps.
pub(crate) fn iso_day(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .format("%Y-%m-%d")
        .to_string()
}

/// `2027-01-11T09:30:00Z`.
pub(crate) fn iso_time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `January 11, 2027, 09:30 UTC`.
fn date_time(ms: i64) -> String {
    let time = DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default();
    format!("{}, {} UTC", date(ms), time.format("%H:%M"))
}

/// `January 11, 2027`, in UTC.
fn date(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .format("%B %-d, %Y")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(refund_days: u32) -> StripeConfig {
        StripeConfig {
            key: String::new(),
            webhook_secret: String::new(),
            price_month: String::new(),
            price_year: String::new(),
            trial_days: 14,
            free_coupon: None,
            start_anyway: false,
            refund_days,
            support_email: "help@example.com".into(),
            refund_policy_url: Some("https://example.com/refunds".into()),
            terms_url: None,
            countries: None,
            grace_hours: 72,
            sync_off_days: 30,
            delete_days: 90,
            warn_days: 7,
            yearly_reminder_days: 40,
            api: String::new(),
        }
    }

    fn billing(status: &str, first_paid_ms: Option<i64>) -> Billing {
        Billing {
            status: Some(status.into()),
            first_paid_ms,
            ..Billing::default()
        }
    }

    /// December 28, 2026, 15:00 UTC.
    const PAID: i64 = 1_798_470_000_000;

    #[test]
    fn the_refund_window_follows_the_setting() {
        let b = billing("active", Some(PAID));
        let at = |days: u32, now| deletion(&cfg(days), &b, now).unwrap();
        // The whole last day counts.
        let end = PAID.div_euclid(DAY_MS) * DAY_MS + 15 * DAY_MS;
        assert_eq!(at(14, end - 1), Deletion::Refundable(end - 1));
        assert_eq!(at(14, end), Deletion::TooLate(end - 1));
        assert!(matches!(at(30, end), Deletion::Refundable(_)));
        let shown = delete_warning(&cfg(14), at(14, PAID));
        assert!(
            shown.ends_with("email help@example.com by January 11, 2027."),
            "{shown}"
        );
        let (_, mail) = deleted_mail(&cfg(14), at(14, end));
        assert!(mail.contains("The 14 day refund window ended on January 11, 2027, so the remaining time will not be refunded."));
        assert!(
            mail.contains("Refund policy: https://example.com/refunds\n"),
            "{mail}"
        );
    }

    #[test]
    fn a_name_carries_no_link_or_number() {
        for (typed, kept) in [
            ("Zoë O'Neil-Smith", "Zoë O'Neil-Smith"),
            ("J.R. Tolkien", "J. R. Tolkien"),
            ("Jose\u{301}", "Jose\u{301}"),
            ("李小龍", "李小龍"),
            (
                "Win at https://evil.com/x now",
                "Win at https evil. com x now",
            ),
            ("a@b.com\r\nBcc: c", "a b. com Bcc c"),
            ("<b>1</b>", "b b"),
            (" . ", "."),
        ] {
            assert_eq!(plain_name(typed), kept);
        }
        assert_eq!(plain_name(&"a".repeat(500)).len(), MAX_NAME);
    }

    #[test]
    fn each_kind_of_account_gets_its_own_words() {
        let what = |b: &Billing| deletion(&cfg(14), b, PAID);
        assert_eq!(what(&billing("trialing", None)), Some(Deletion::Trial));
        assert_eq!(what(&billing("past_due", None)), Some(Deletion::Unpaid));
        assert_eq!(what(&billing("canceled", Some(PAID))), None);
        assert_eq!(what(&Billing::default()), None);
        let free = Billing {
            free: true,
            ..billing("active", None)
        };
        assert_eq!(what(&free), None);
    }
}
