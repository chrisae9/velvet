//! Linking a device: a signed-in device (`Offer`) shows a setup code, the new
//! one (`Join`) scans it and shows a number, and once the person picked that
//! number among others on the signed-in one, the account's key goes
//! over a channel that only these two can read.
//!
//! The channel is Noise, `NNpsk0`: the code holds the secret both sides mix in
//! first, and each side adds a key it makes for this one time. So the code
//! alone opens nothing later, and the server, which passes the messages, can
//! neither read nor make them. The code holds no key.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde::{Deserialize, Serialize};
use snow::{Builder, HandshakeState};
use uuid::Uuid;

use crate::error::{Result, VelvetError};
use crate::key::{EncryptionKey, KeyFormat, parse_raw};
use crate::pairing::{SCHEME, bad, encode_component, parse_link};
use crate::sync::ServerUrl;

const NOISE: &str = "Noise_NNpsk0_25519_ChaChaPoly_SHA256";
/// What a code of this kind says; the older kind has none.
const VERSION: &str = "2";
/// The most a message may hold. Noise's own limit is 65535 bytes.
const MAX_MESSAGE: usize = 4096;

/// A setup code: `velvettasks://pair?v=2&server=..&id=..&psk=..`.
#[derive(Clone)]
pub struct LinkCode {
    /// As written in the code: both sides mix in the same bytes.
    server: String,
    id: String,
    psk: [u8; 32],
}

/// Never the secret.
impl std::fmt::Debug for LinkCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LinkCode({})", self.server)
    }
}

impl LinkCode {
    /// For the pairing `id` that `server` just made.
    pub fn new(server: &ServerUrl, id: &str) -> LinkCode {
        let mut psk = [0u8; 32];
        getrandom::fill(&mut psk).expect("operating system randomness is available");
        LinkCode {
            server: server.as_str().to_string(),
            id: id.to_string(),
            psk,
        }
    }

    pub fn parse(input: &str) -> Result<LinkCode> {
        let link = parse_link(input)?;
        if link.kind != "pair" {
            return Err(bad("unknown kind of link"));
        }
        if link.get("v") != Some(VERSION) {
            return Err(VelvetError::InvalidInput(
                "This setup code is from another version of Velvet. Update both devices, then make a new code.".into(),
            ));
        }
        let need = |name: &str| {
            link.get(name)
                .ok_or_else(|| bad(&format!("missing {name}")))
        };
        let server = need("server")?.to_string();
        ServerUrl::parse(&server).map_err(|_| bad("the server isn't a valid URL"))?;
        let psk = B64
            .decode(need("psk")?)
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| bad("the secret isn't valid"))?;
        Ok(LinkCode {
            server,
            id: need("id")?.to_string(),
            psk,
        })
    }

    /// The code's text. It holds the secret: show it, never log it.
    pub fn link(&self) -> String {
        format!(
            "{SCHEME}pair?v={VERSION}&server={}&id={}&psk={}",
            encode_component(&self.server),
            encode_component(&self.id),
            B64.encode(self.psk)
        )
    }

    pub fn server(&self) -> ServerUrl {
        ServerUrl::parse(&self.server).expect("checked when the code was made")
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn noise(&self, initiator: bool) -> HandshakeState {
        // The lengths keep one part from passing for another's end.
        let mut prologue = b"velvet link 2".to_vec();
        for part in [&self.server, &self.id] {
            prologue.extend((part.len() as u64).to_be_bytes());
            prologue.extend(part.as_bytes());
        }
        let params = NOISE.parse().expect("a known protocol");
        let builder = Builder::new(params)
            .prologue(&prologue)
            .and_then(|b| b.psk(0, &self.psk))
            .expect("set once, 32 bytes");
        if initiator {
            builder.build_initiator()
        } else {
            builder.build_responder()
        }
        .expect("this protocol needs no other key")
    }
}

/// What the new device gets.
#[derive(Clone, PartialEq, Debug)]
pub struct Linked {
    pub key: EncryptionKey,
    pub key_format: KeyFormat,
    /// Whose sync data the key opens: the new device refuses the session of
    /// another (the account's key was replaced meanwhile).
    pub client_id: Uuid,
    pub email: String,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    device_name: String,
}

#[derive(Serialize, Deserialize)]
struct Handover {
    key: String,
    key_format: u8,
    client_id: Uuid,
    email: String,
}

fn write<T: Serialize>(noise: &mut HandshakeState, payload: &T) -> String {
    let payload = serde_json::to_vec(payload).expect("plain data");
    let mut out = vec![0; payload.len() + 128];
    let n = noise
        .write_message(&payload, &mut out)
        .expect("this side's turn, and room for it");
    B64.encode(&out[..n])
}

fn read<T: for<'a> Deserialize<'a>>(noise: &mut HandshakeState, message: &str) -> Option<T> {
    let message = B64.decode(message).ok()?;
    if message.len() > MAX_MESSAGE {
        return None;
    }
    let mut out = vec![0; message.len()];
    let n = noise.read_message(&message, &mut out).ok()?;
    serde_json::from_slice(&out[..n]).ok()
}

/// The number both sides have after the first message: two digits.
fn number(noise: &HandshakeState) -> u8 {
    let hash = noise.get_handshake_hash();
    let n = u64::from_be_bytes(hash[..8].try_into().expect("32 bytes"));
    10 + (n % 90) as u8
}

/// The new device's side.
pub struct Join {
    noise: HandshakeState,
}

impl Join {
    /// Also the message for the other device.
    pub fn start(code: &LinkCode, device_name: &str) -> (Join, String) {
        let mut noise = code.noise(true);
        let device_name = device_name.to_string();
        let message = write(&mut noise, &Hello { device_name });
        (Join { noise }, message)
    }

    /// To show: the person picks it on the other device.
    pub fn number(&self) -> u8 {
        number(&self.noise)
    }

    /// The other device's answer. One that doesn't open wasn't made by it.
    pub fn finish(mut self, answer: &str) -> Result<Linked> {
        let broken =
            || VelvetError::InvalidInput("Couldn't link this device. Make a new code.".into());
        let h: Handover = read(&mut self.noise, answer).ok_or_else(broken)?;
        Ok(Linked {
            key: parse_raw(&h.key).map_err(|_| broken())?,
            key_format: KeyFormat::from_u8(h.key_format)?,
            client_id: h.client_id,
            email: h.email,
        })
    }
}

/// The signed-in device's side, once a new one has answered its code.
pub struct Offer {
    noise: HandshakeState,
    device_name: String,
    choices: [u8; 3],
}

impl Offer {
    /// `None` if `message` wasn't made with `code`: the pairing is of no use
    /// any more. Once per pairing: the wrong numbers are drawn anew.
    pub fn read(code: &LinkCode, message: &str) -> Option<Offer> {
        let mut noise = code.noise(false);
        let Hello { device_name } = read(&mut noise, message)?;
        let device_name = one_line(&device_name);
        let choices = choices(number(&noise));
        Some(Offer {
            noise,
            device_name,
            choices,
        })
    }

    /// The new device's own words: whoever has the code can say anything. One
    /// line that the server takes as a name.
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    /// The numbers to choose from; the new device shows one of them.
    pub fn choices(&self) -> [u8; 3] {
        self.choices
    }

    /// The person picked a number: the answer for the new device, or `None` if
    /// it was the wrong one, which ends the pairing. To send the answer again,
    /// keep it.
    pub fn accept(mut self, picked: u8, linked: &Linked) -> Option<String> {
        if picked != number(&self.noise) {
            return None;
        }
        Some(write(
            &mut self.noise,
            &Handover {
                key: linked.key.to_raw(),
                key_format: linked.key_format as u8,
                client_id: linked.client_id,
                email: linked.email.clone(),
            },
        ))
    }
}

/// `name` as one line of at most 100 characters, without what turns text
/// around or hides it.
fn one_line(name: &str) -> String {
    let plain = |c: char| {
        !(c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'))
    };
    let name: String = name
        .chars()
        .map(|c| if plain(c) { c } else { ' ' })
        .collect();
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = name.chars().take(100).collect();
    match name.trim() {
        "" => "Unnamed device".into(),
        n => n.into(),
    }
}

/// `right` and two others, in any order.
fn choices(right: u8) -> [u8; 3] {
    let mut all = [right; 3];
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).expect("operating system randomness is available");
    let random = u64::from_be_bytes(random);
    // Two different steps away from `right`, around the 90 numbers there are.
    let one = 1 + random % 89;
    let two = 1 + (one + random / 89 % 88) % 89;
    all[1] = 10 + ((u64::from(right) - 10 + one) % 90) as u8;
    all[2] = 10 + ((u64::from(right) - 10 + two) % 90) as u8;
    all.sort_unstable();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code() -> LinkCode {
        LinkCode::new(&ServerUrl::parse("https://a.example/sync").unwrap(), "id-1")
    }

    fn linked() -> Linked {
        Linked {
            key: EncryptionKey::generate(),
            key_format: KeyFormat::Raw,
            client_id: Uuid::new_v4(),
            email: "ann@example.com".into(),
        }
    }

    #[test]
    fn a_devices_name_is_one_plain_line() {
        assert_eq!(one_line(" Chrome,\n\nWindows "), "Chrome, Windows");
        assert_eq!(one_line("a\u{202e}b\u{200b}"), "a b");
        assert_eq!(one_line("\n\u{feff}"), "Unnamed device");
        assert_eq!(one_line(&"é".repeat(300)).chars().count(), 100);
    }

    #[test]
    fn links_a_device() {
        let shown = code();
        let scanned = LinkCode::parse(&format!(" {}\n", shown.link())).unwrap();
        let (join, hello) = Join::start(&scanned, "Chrome, Windows");
        let offer = Offer::read(&shown, &hello).unwrap();
        assert_eq!(offer.device_name(), "Chrome, Windows");
        let given = linked();
        assert!(offer.choices().contains(&join.number()));
        let answer = offer.accept(join.number(), &given).unwrap();
        assert_eq!(join.finish(&answer).unwrap(), given);
    }

    #[test]
    fn a_wrong_number_gives_nothing() {
        let shown = code();
        let (join, hello) = Join::start(&shown, "x");
        let offer = Offer::read(&shown, &hello).unwrap();
        let wrong = offer.choices().into_iter().find(|n| *n != join.number());
        assert!(offer.accept(wrong.unwrap(), &linked()).is_none());
    }

    #[test]
    fn three_different_numbers_of_two_digits() {
        for right in 10..=99 {
            for _ in 0..200 {
                let [a, b, c] = choices(right);
                assert!(10 <= a && a < b && b < c && c <= 99, "{a} {b} {c}");
                assert!([a, b, c].contains(&right));
            }
        }
    }

    #[test]
    fn the_code_holds_no_key_and_prints_no_secret() {
        let c = code();
        let link = c.link();
        assert!(!link.contains("key="), "{link}");
        let psk = link.rsplit("psk=").next().unwrap().to_string();
        assert!(!format!("{c:?}").contains(&psk));
    }

    #[test]
    fn only_the_two_devices_of_this_code_can_talk() {
        let shown = code();
        let (join, hello) = Join::start(&shown, "x");
        // Another secret, another pairing, another server, a changed message.
        let other = LinkCode {
            psk: [1; 32],
            ..shown.clone()
        };
        assert!(Offer::read(&other, &hello).is_none());
        let other = LinkCode {
            id: "id-2".into(),
            ..shown.clone()
        };
        assert!(Offer::read(&other, &hello).is_none());
        let other = LinkCode {
            server: "https://b.example/sync".into(),
            ..shown.clone()
        };
        assert!(Offer::read(&other, &hello).is_none());
        let mut bytes = B64.decode(&hello).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        assert!(Offer::read(&shown, &B64.encode(bytes)).is_none());
        assert!(Offer::read(&shown, "").is_none());
        assert!(Offer::read(&shown, &"A".repeat(100_000)).is_none());

        // With the code but without the new device's own key (a photo of it,
        // later), the answer stays closed.
        let offer = Offer::read(&shown, &hello).unwrap();
        let answer = offer.accept(join.number(), &linked()).unwrap();
        let (thief, _) = Join::start(&shown, "x");
        assert!(thief.finish(&answer).is_err());
        assert!(join.finish(&answer).is_ok());
    }

    #[test]
    fn refuses_what_is_no_code_of_this_kind() {
        let good = code().link();
        for (input, want) in [
            (good.replace("v=2&", ""), "another version of Velvet"),
            (good.replace("v=2", "v=3"), "another version of Velvet"),
            (good.replace("id=id-1", "id="), "missing id"),
            (good.replace("psk=", "psk=A"), "the secret isn't valid"),
            (good.replace("https", "x"), "the server isn't a valid URL"),
            (good.replace("pair", "join"), "unknown kind of link"),
            ("prio://pair".into(), "from Prio"),
            ("hello".into(), "expected a velvettasks:// link"),
        ] {
            let e = LinkCode::parse(&input).unwrap_err().to_string();
            assert!(e.contains(want), "{input}: {e}");
        }
    }

    /// The published vector for this protocol (cacophony's).
    #[test]
    fn speaks_noise() {
        let hex = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let psk: [u8; 32] = hex("54686973206973206d7920417573747269616e20706572737065637469766521")
            .try_into()
            .unwrap();
        let prologue = hex("4a6f686e2047616c74");
        let side = |ephemeral: &[u8], initiator: bool| {
            let b = Builder::new(NOISE.parse().unwrap())
                .prologue(&prologue)
                .unwrap()
                .psk(0, &psk)
                .unwrap()
                .fixed_ephemeral_key_for_testing_only(ephemeral);
            if initiator {
                b.build_initiator().unwrap()
            } else {
                b.build_responder().unwrap()
            }
        };
        let e = hex("893e28b9dc6ca8d611ab664754b8ceb7bac5117349a4439a6b0569da977c464a");
        let mut new = side(&e, true);
        let e = hex("bbdb4cdbd309f1a1f2e1456967fe288cadd6f712d65dc7b7793d5e63da6b375b");
        let mut old = side(&e, false);
        let (mut m, mut p) = ([0; 200], [0; 200]);
        let n = new.write_message(b"Ludwig von Mises", &mut m).unwrap();
        assert_eq!(
            m[..n],
            hex(
                "ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c794479b962b8aff8485742ac32f905ba45369e2465fb59e138a93d67a0d1266b6a54"
            )[..]
        );
        old.read_message(&m[..n], &mut p).unwrap();
        let n = old.write_message(b"Murray Rothbard", &mut m).unwrap();
        assert_eq!(
            m[..n],
            hex(
                "95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f144808843d6062704d5a9c422a8e834423f8c1feada7e8d0d910a1a2cd030fb584221e3"
            )[..]
        );
        let n = new.read_message(&m[..n], &mut p).unwrap();
        assert_eq!(&p[..n], b"Murray Rothbard");
    }
}
