//! `velvettasks://` links: what setup codes are ([`crate::linking::LinkCode`]).

use crate::error::{Result, VelvetError};

/// What a setup code starts with.
pub const SCHEME: &str = "velvettasks://";

/// The refusal of a code made by Prio, before the rename.
const OLD_CODE: &str = "This setup code is from Prio. Make a new one in Velvet.";

pub(crate) fn bad(msg: &str) -> VelvetError {
    VelvetError::InvalidInput(format!("invalid setup code: {msg}"))
}

/// JS `encodeURIComponent`: everything but `A-Z a-z 0-9 - _ . ! ~ * ' ( )`.
pub(crate) fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `decodeURIComponent`, without `+` handling. `None` for a bad escape.
fn decode_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            // `from_str_radix` alone would take "+f".
            if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A `velvettasks://` link taken apart; its parameters are decoded, and empty
/// ones left out.
pub(crate) struct Link {
    pub kind: String,
    params: Vec<(String, String)>,
}

impl Link {
    pub fn get(&self, name: &str) -> Option<&str> {
        let found = self.params.iter().rev().find(|(k, _)| k == name)?;
        Some(&found.1)
    }
}

pub(crate) fn parse_link(input: &str) -> Result<Link> {
    let t: String = input.split_whitespace().collect();
    let has = |scheme: &str| {
        t.get(..scheme.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
    };
    if has("prio://") {
        return Err(VelvetError::InvalidInput(OLD_CODE.into()));
    }
    if !has(SCHEME) {
        return Err(bad("expected a velvettasks:// link"));
    }
    let rest = &t[SCHEME.len()..];
    let (head, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut params = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = decode_component(v).ok_or_else(|| bad(&format!("bad escape in {k}")))?;
        if !v.is_empty() {
            params.push((k.to_string(), v));
        }
    }
    Ok(Link {
        kind: head.trim_end_matches('/').to_ascii_lowercase(),
        params,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_a_link_apart() {
        let l = parse_link(" VELVETTASKS://Pair/?a=x%26y+z&b=&a=2 &c=%C3%A9\n").unwrap();
        assert_eq!(l.kind, "pair");
        assert_eq!((l.get("a"), l.get("b")), (Some("2"), None));
        assert_eq!(l.get("c"), Some("é"));
        for no in ["", "hello", "https://a.example", "prio1:abc"] {
            assert!(parse_link(no).is_err(), "{no}");
        }
    }

    #[test]
    fn old_prio_code_is_refused_clearly() {
        for input in ["prio://pair?grant=g", " PRIO://Pair?key=x\n"] {
            match parse_link(input) {
                Err(VelvetError::InvalidInput(m)) => assert_eq!(m, OLD_CODE),
                _ => panic!("{input} was taken"),
            }
        }
    }

    #[test]
    fn escapes_are_strict_and_plus_is_a_plus() {
        assert_eq!(decode_component("a%2Bb+c").as_deref(), Some("a+b+c"));
        for bad in ["%+f", "%-1", "% 1", "%4", "%", "%zz", "%f+"] {
            assert_eq!(decode_component(bad), None, "{bad}");
        }
        assert_eq!(
            encode_component("g&k=x y+z#%/é"),
            "g%26k%3Dx%20y%2Bz%23%25%2F%C3%A9"
        );
    }
}
