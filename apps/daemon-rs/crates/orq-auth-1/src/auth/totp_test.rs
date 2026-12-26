//! Port of apps/daemon/src/auth/totp.test.ts: TOTP against the RFC 6238 appendix B SHA-1 vectors (cut to 6 digits), the ±1 step window, replay
//! refusal, base32 and the enrollment URI.
use super::*;
use rt::uri::decode_uri_component;
use rt::url::Url;

/// RFC 6238's SHA-1 key.
fn rfc_secret() -> String {
    base32_encode(b"12345678901234567890")
}

fn matched(code: &str, at_ms: i64) -> Option<i64> {
    match_totp(&rfc_secret(), code, at_ms, -1).unwrap()
}

/// the RFC 6238 SHA-1 vectors verify at their time and step
#[rt::test]
async fn the_rfc_6238_vectors_verify() {
    assert_eq!(rfc_secret(), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
    let vectors = [
        (59, "287082"),
        (1111111109, "081804"),
        (1111111111, "050471"),
        (1234567890, "005924"),
        (2000000000, "279037"),
        (20000000000, "353130"),
    ];
    for (seconds, code) in vectors {
        assert_eq!(matched(code, seconds * 1000), Some(seconds / 30), "T={seconds}");
    }
}

/// a code is accepted one step either side and no further; a used step is refused
#[rt::test]
async fn the_window_is_one_step() {
    // 287082 is step 1 (seconds 30–59).
    assert_eq!(matched("287082", 0), Some(1), "one step early");
    assert_eq!(matched("287082", 89_000), Some(1), "one step late");
    assert_eq!(matched("287082", 90_000), None, "two steps late");
    assert_eq!(match_totp(&rfc_secret(), "287082", 59_000, 1).unwrap(), None, "its step was already used");
    assert_eq!(matched("287083", 59_000), None);
    assert_eq!(matched("28708", 59_000), None);
    assert_eq!(matched("2870820", 59_000), None);
}

/// base32 round-trips any bytes and a new secret is 20 bytes
#[rt::test]
async fn base32_round_trips() {
    for length in [0, 1, 2, 3, 4, 5, 6, 19, 20, 33] {
        let bytes: Vec<u8> = (0..length).map(|i: u32| (i * 37 + 11) as u8).collect();
        assert_eq!(base32_decode(&base32_encode(&bytes)).unwrap(), bytes);
    }
    assert_eq!(base32_decode("mzxw 6ytb oi======").unwrap(), b"foobar", "RFC 4648 vector, any case and padding");
    assert!(base32_decode("MZXW1").is_err());
    let secret = generate_totp_secret();
    assert!(re!(r"^[A-Z2-7]{32}$").test(&secret));
    assert_eq!(base32_decode(&secret).unwrap().len(), 20);
    assert_ne!(generate_totp_secret(), secret);
}

/// the otpauth URI names the server and encodes the account
#[rt::test]
async fn the_otpauth_uri() {
    let uri = otpauth_uri(OtpauthUriInput { secret: "JBSWY3DPEHPK3PXP", username: "admin", host: "agents.example.io:8443" });
    let expected = "otpauth://totp/Orquester:admin%40agents.example.io%3A8443?secret=JBSWY3DPEHPK3PXP&issuer=Orquester&algorithm=SHA1&digits=6&period=30";
    assert_eq!(uri, expected);
    let odd = Url::parse(&otpauth_uri(OtpauthUriInput { secret: "JBSWY3DPEHPK3PXP", username: "a b/c?", host: "h" })).unwrap();
    assert_eq!(decode_uri_component(odd.pathname()).unwrap(), "/Orquester:a b/c?@h");
    assert_eq!(odd.search_params().get("secret").as_deref(), Some("JBSWY3DPEHPK3PXP"));
}
