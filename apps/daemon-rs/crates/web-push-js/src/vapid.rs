//! Who is asking: RFC 8292.
use crate::{ContentEncoding, warn};
use rt::crypto::{self, DsaEncoding, EcdhP256};
use rt::http::HttpHeaders;
use rt::url::Url;
use rt::{Error, Result, base64, json, time};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::RefCell;

/// `VapidKeys`: a P-256 key pair in base64url.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VapidKeys {
    /// 65 bytes: what the browser subscribes with.
    pub public_key: String,
    /// 32 bytes.
    pub private_key: String,
}

/// `vapidDetails`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VapidDetails {
    /// A `mailto:` or `https:` URL to reach the sender.
    pub subject: String,
    pub public_key: String,
    pub private_key: String,
}
impl VapidDetails {
    /// `{ subject, publicKey, privateKey }`; nothing is checked until it is used.
    pub fn new(subject: impl Into<String>, public_key: impl Into<String>, private_key: impl Into<String>) -> Self {
        Self { subject: subject.into(), public_key: public_key.into(), private_key: private_key.into() }
    }
}

thread_local!(static DETAILS: RefCell<Option<VapidDetails>> = const { RefCell::new(None) });
/// What [`set_vapid_details`] left.
pub(crate) fn kept() -> Option<VapidDetails> {
    DETAILS.with_borrow(Clone::clone)
}

/// `generateVAPIDKeys()`.
pub fn generate_vapid_keys() -> VapidKeys {
    let pair = EcdhP256::generate();
    VapidKeys { public_key: base64::encode_url(pair.public_key()), private_key: base64::encode_url(pair.private_key()) }
}

/// `setVapidDetails(subject, publicKey, privateKey)`: for every later request without its own. Kept per thread.
pub fn set_vapid_details(subject: &str, public_key: &str, private_key: &str) -> Result<()> {
    check(subject, public_key, private_key)?;
    DETAILS.set(Some(VapidDetails::new(subject, public_key, private_key)));
    Ok(())
}
/// `setVapidDetails(null)`.
pub fn clear_vapid_details() {
    DETAILS.set(None);
}

fn check(subject: &str, public_key: &str, private_key: &str) -> Result<()> {
    let refuse = |m: String| Err(Error::new(m));
    if subject.is_empty() {
        return refuse("No subject set in vapidDetails.subject.".into());
    }
    let Ok(url) = Url::parse(subject) else { return refuse(format!("Vapid subject is not a valid URL. {subject}")) };
    if !matches!(url.protocol(), "https:" | "mailto:") {
        return refuse(format!("Vapid subject is not an https: or mailto: URL. {subject}"));
    }
    if url.hostname() == "localhost" {
        warn("Vapid subject points to a localhost web URI, which is unsupported by Apple's push notification server and will result in a BadJwtToken error when sending notifications.");
    }
    for (key, name, missing, size) in [(public_key, "public", "vapidDetails.publicKey", 65), (private_key, "private", "in vapidDetails.privateKey", 32)] {
        if key.is_empty() {
            return refuse(format!("No key set {missing}"));
        }
        if !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return refuse(format!("Vapid {name} key must be a URL safe Base 64 (without \"=\")"));
        }
        if base64::decode(key).len() != size {
            return refuse(format!("Vapid {name} key should be {size} bytes long when decoded."));
        }
    }
    Ok(())
}

const DAY: i64 = 24 * 60 * 60;

/// `getVapidHeaders(audience, subject, publicKey, privateKey, contentEncoding, expiration)`: `Authorization`, and
/// `Crypto-Key` for `aesgcm`. `expiration` is in seconds since 1970; `None` or 0 is twelve hours from now.
pub fn get_vapid_headers(audience: &str, subject: &str, public_key: &str, private_key: &str, encoding: ContentEncoding, expiration: Option<i64>) -> Result<HttpHeaders> {
    if audience.is_empty() {
        return Err(Error::new("No audience could be generated for VAPID."));
    }
    if !Url::can_parse(audience) {
        return Err(Error::new(format!("VAPID audience is not a url. {audience}")));
    }
    check(subject, public_key, private_key)?;
    let now = time::now_ms().div_euclid(1000);
    let expiration = match expiration.unwrap_or(0) {
        0 => now + DAY / 2,
        e if e < 0 => return Err(Error::new("`expiration` must be a positive integer")),
        e if e >= now + DAY => return Err(Error::new("`expiration` value is greater than maximum of 24 hours")),
        e => e,
    };
    let part = |v: serde_json::Value| base64::encode_url(json::stringify(&v));
    let claims = format!("{}.{}", part(json!({ "typ": "JWT", "alg": "ES256" })), part(json!({ "aud": audience, "exp": expiration, "sub": subject })));
    let token = format!("{claims}.{}", base64::encode_url(sign(claims.as_bytes(), base64::decode(private_key))?));

    let mut headers = HttpHeaders::new();
    match encoding {
        ContentEncoding::Aes128Gcm => {
            headers.set("Authorization", format!("vapid t={token}, k={public_key}"));
        }
        ContentEncoding::AesGcm => {
            headers.set("Authorization", format!("WebPush {token}")).set("Crypto-Key", format!("p256ecdsa={public_key}"));
        }
    }
    Ok(headers)
}

/// ES256. OpenSSL takes any 32 bytes as the key, and counts them modulo the order of the curve.
fn sign(data: &[u8], key: Vec<u8>) -> Result<Vec<u8>> {
    let pair = EcdhP256::from_private_key(&reduced(key))?;
    let (public, private) = (pair.public_key(), pair.private_key());
    let part = |b: &[u8]| base64::encode_url(b);
    let jwk = json!({ "kty": "EC", "crv": "P-256", "x": part(&public[1..33]), "y": part(&public[33..]), "d": part(&private) });
    crypto::sign_with(Some("sha256"), data, &crypto::create_private_key_jwk(&jwk)?, DsaEncoding::IeeeP1363)
}
fn reduced(mut key: Vec<u8>) -> Vec<u8> {
    const ORDER: [u8; 32] = [
        0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63, 0x25, 0x51,
    ];
    if key.as_slice() >= ORDER.as_slice() {
        let mut borrow = 0;
        for (k, o) in key.iter_mut().zip(ORDER).rev() {
            let d = i16::from(*k) - i16::from(o) - borrow;
            borrow = i16::from(d < 0);
            *k = d.rem_euclid(256) as u8;
        }
    }
    key
}
