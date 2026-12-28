//! The few Stripe calls Velvet makes: plain HTTPS with form bodies, on a
//! pinned API version.

use std::time::Duration;

use ring::hmac;
use serde_json::Value;

/// The API version the answers are read as, whatever the account's default.
const VERSION: &str = "2026-11-18.endive";
/// Stripe's address (`StripeConfig::api`; tests use their own).
pub(crate) const API: &str = "https://api.stripe.com";
/// How old a webhook's signature may be, as in Stripe's own libraries.
const TOLERANCE_S: i64 = 5 * 60;

/// A failed call: Stripe's status and error code. Its message is left out,
/// since it can quote the request.
#[derive(Debug)]
pub(crate) struct StripeError {
    /// `None`: no answer.
    pub(crate) status: Option<u16>,
    code: String,
}

impl StripeError {
    /// An answer without what was asked for.
    pub(crate) fn unreadable() -> StripeError {
        StripeError {
            status: None,
            code: "unreadable answer".into(),
        }
    }

    /// Whether another call is likely to fail too: no answer, a wrong key,
    /// too many calls, or a fault on Stripe's side.
    pub(crate) fn is_general(&self) -> bool {
        !matches!(self.status, Some(400 | 402 | 404 | 409))
    }
}

impl std::fmt::Display for StripeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => write!(f, "Stripe answered {status} ({})", self.code),
            None => write!(f, "no answer from Stripe ({})", self.code),
        }
    }
}

pub(crate) struct Client {
    http: reqwest::Client,
    api: String,
    key: String,
}

impl Client {
    pub(crate) fn new(api: &str, key: &str) -> Result<Client, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| format!("building the HTTP client failed: {e}"))?;
        Ok(Client {
            http,
            api: api.trim_end_matches('/').to_string(),
            key: key.to_string(),
        })
    }

    pub(crate) async fn get(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Value, StripeError> {
        let url = format!("{}/v1/{path}", self.api);
        self.send(self.http.get(url).query(query)).await
    }

    pub(crate) async fn post(
        &self,
        path: &str,
        form: &[(&str, &str)],
    ) -> Result<Value, StripeError> {
        let url = format!("{}/v1/{path}", self.api);
        self.send(self.http.post(url).form(form)).await
    }

    pub(crate) async fn delete(&self, path: &str) -> Result<Value, StripeError> {
        let url = format!("{}/v1/{path}", self.api);
        self.send(self.http.delete(url)).await
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value, StripeError> {
        let no_answer = |e: reqwest::Error| StripeError {
            status: None,
            code: if e.is_timeout() { "timeout" } else { "network" }.to_string(),
        };
        let resp = req
            .bearer_auth(&self.key)
            .header("Stripe-Version", VERSION)
            .send()
            .await
            .map_err(no_answer)?;
        let status = resp.status();
        let body = resp.bytes().await.map_err(no_answer)?;
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if status.is_success() && body.is_object() {
            return Ok(body);
        }
        let error = &body["error"];
        let code = error["code"].as_str().or(error["type"].as_str());
        Err(StripeError {
            status: Some(status.as_u16()),
            code: code.unwrap_or("unreadable answer").to_string(),
        })
    }
}

/// Whether `header` (`Stripe-Signature`: `t=<seconds>,v1=<hex>,...`) signs
/// `body` with `secret`, not more than five minutes from `now_ms`.
pub(crate) fn signed(header: &str, body: &[u8], secret: &str, now_ms: i64) -> bool {
    let parts = || header.split(',').filter_map(|p| p.trim().split_once('='));
    let Some(at) = parts().find(|(k, _)| *k == "t").map(|(_, v)| v) else {
        return false;
    };
    let fresh = at
        .parse::<i64>()
        .is_ok_and(|t| (now_ms / 1000).abs_diff(t) <= TOLERANCE_S as u64);
    if !fresh {
        return false;
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let message = [at.as_bytes(), b".", body].concat();
    parts()
        .filter(|(k, _)| *k == "v1")
        .filter_map(|(_, v)| unhex(v))
        .any(|tag| hmac::verify(&key, &message, &tag).is_ok())
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(t: i64, body: &[u8], secret: &str) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let tag = hmac::sign(&key, &[t.to_string().as_bytes(), b".", body].concat());
        let hex: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        format!("t={t},v1={hex},v0=00")
    }

    #[test]
    fn only_a_fresh_signature_of_this_body_passes() {
        let (body, now) = (b"{}".as_slice(), 1_800_000_000);
        let ok = header(now, body, "whsec_a");
        assert!(signed(&ok, body, "whsec_a", now * 1000));
        assert!(signed(&ok, body, "whsec_a", (now + 300) * 1000));
        assert!(!signed(&ok, body, "whsec_a", (now + 301) * 1000));
        assert!(!signed(&ok, body, "whsec_a", (now - 301) * 1000));
        assert!(!signed(&ok, b"{ }", "whsec_a", now * 1000));
        assert!(!signed(&ok, body, "whsec_b", now * 1000));
        // The time is signed too.
        let moved = ok.replace("t=1800000000", "t=1800000001");
        assert!(!signed(&moved, body, "whsec_a", now * 1000));
        // While a secret is being replaced there are two signatures.
        let old = header(now, body, "whsec_old").replace(",v0=00", "");
        let new = ok.split_once(',').unwrap().1;
        assert!(signed(&format!("{old},{new}"), body, "whsec_a", now * 1000));
        for bad in [
            "",
            "t=",
            "t=1800000000",
            "t=1800000000,v1=",
            "v1=zz",
            "t=1800000000,v1=é",
        ] {
            assert!(!signed(bad, body, "whsec_a", now * 1000), "{bad}");
        }
    }
}
