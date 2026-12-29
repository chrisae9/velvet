//! What the phone app and the command line say about the subscription. The
//! buttons are on the server's web page ([`Billing::page`]), which has its own
//! words with prices (`apps/web/src/billing/text.ts`): change both together.

use crate::account::Billing;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;

/// Dates at least this far away say their year.
const FAR_DAYS: i64 = 180;

/// The subscription in a sentence, and what its web page is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub text: String,
    /// The words on the button to the page, and the page; `None` when there is
    /// nothing to do there.
    pub open: Option<(&'static str, String)>,
}

pub fn summary(b: &Billing, now: DateTime<Utc>, tz: Tz) -> Summary {
    let (text, button) = words(b, now, tz);
    // The apps open it, so nothing but a web page.
    let web = |p: &&String| p.starts_with("https://") || p.starts_with("http://");
    let page = b.page.as_ref().filter(web).cloned();
    Summary {
        text,
        open: button.zip(page),
    }
}

fn words(b: &Billing, now: DateTime<Utc>, tz: Tz) -> (String, Option<&'static str>) {
    const MANAGE: Option<&str> = Some("Manage subscription");
    const RENEW: Option<&str> = Some("Renew");
    let until = b.paid_until.and_then(DateTime::from_timestamp_millis);
    let day = until.map(|at| {
        let format = match (at - now).num_days() >= FAR_DAYS {
            true => "%B %-d, %Y",
            false => "%B %-d",
        };
        at.with_timezone(&tz).format(format).to_string()
    });
    let cancelled = |day: &str| format!("Cancelled. Sync works until {day}.");
    let ended = || "Your subscription has ended.".to_string();
    let running = matches!(
        b.status.as_str(),
        "trialing" | "active" | "past_due" | "unpaid" | "paused"
    );
    if running {
        return match (b.status.as_str(), day) {
            _ if b.free && !b.ends => ("Free account.".into(), None),
            ("past_due" | "unpaid" | "paused", _) => (
                "Payment failed. Update your card to keep syncing.".into(),
                Some("Update card"),
            ),
            (_, None) => ("Subscribed.".into(), MANAGE),
            (_, Some(day)) if b.ends => (cancelled(&day), MANAGE),
            ("trialing", Some(day)) => (format!("Trial ends {day}."), MANAGE),
            (_, Some(day)) => (format!("Renews {day}."), MANAGE),
        };
    }
    let said = b.sync_message.clone();
    match (b.sync.as_str(), day) {
        ("never", _) => (
            said.unwrap_or_else(|| "No subscription.".into()),
            Some("Subscribe"),
        ),
        ("on", Some(day)) if until.is_some_and(|at| at > now) => (cancelled(&day), RENEW),
        _ => (said.unwrap_or_else(ended), RENEW),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::America::Los_Angeles;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 28, 20, 0, 0).unwrap()
    }

    fn billing(more: serde_json::Value) -> Billing {
        // 6 PM on February 10 in Los Angeles, the 11th in UTC.
        let until = Utc.with_ymd_and_hms(2027, 2, 11, 2, 0, 0).unwrap();
        let mut b = serde_json::json!({
            "sync": "on", "status": "active", "interval": "month",
            "paid_until": until.timestamp_millis(), "page": "https://x.test/#/billing",
        });
        for (k, v) in more.as_object().unwrap() {
            b[k] = v.clone();
        }
        serde_json::from_value(b).unwrap()
    }

    #[test]
    fn it_says_where_it_stands_and_what_the_page_is_for() {
        let year = Utc.with_ymd_and_hms(2027, 12, 28, 20, 0, 0).unwrap();
        for (more, text, button) in [
            (
                serde_json::json!({}),
                "Renews February 10.",
                "Manage subscription",
            ),
            (
                serde_json::json!({ "paid_until": year.timestamp_millis() }),
                "Renews December 28, 2027.",
                "Manage subscription",
            ),
            (
                serde_json::json!({ "status": "trialing" }),
                "Trial ends February 10.",
                "Manage subscription",
            ),
            (
                serde_json::json!({ "ends": true }),
                "Cancelled. Sync works until February 10.",
                "Manage subscription",
            ),
            (
                serde_json::json!({ "status": "past_due" }),
                "Payment failed. Update your card to keep syncing.",
                "Update card",
            ),
            (serde_json::json!({ "free": true }), "Free account.", ""),
            (
                serde_json::json!({ "status": "canceled" }),
                "Cancelled. Sync works until February 10.",
                "Renew",
            ),
            (
                serde_json::json!({ "status": "canceled", "paid_until": 1000 }),
                "Your subscription has ended.",
                "Renew",
            ),
            (
                serde_json::json!({ "status": "canceled", "sync": "off", "sync_message": "Paused." }),
                "Paused.",
                "Renew",
            ),
            (
                serde_json::json!({ "status": "none", "sync": "never", "sync_message": "Pay.", "paid_until": null }),
                "Pay.",
                "Subscribe",
            ),
        ] {
            let s = summary(&billing(more), now(), Los_Angeles);
            let open = s.open.as_ref().map_or("", |(button, _)| button);
            assert_eq!((s.text.as_str(), open), (text, button));
        }
    }

    #[test]
    fn only_a_web_page_is_opened() {
        for page in [
            serde_json::json!("intent://x"),
            serde_json::json!("file:///x"),
            serde_json::Value::Null,
        ] {
            let b = billing(serde_json::json!({ "page": page }));
            assert_eq!(summary(&b, now(), Los_Angeles).open, None);
        }
    }
}
