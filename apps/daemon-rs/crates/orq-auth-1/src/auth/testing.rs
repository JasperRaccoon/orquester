//! Port of apps/daemon/src/auth/testing.ts
//!
//! Route tests: an in-memory session store holding one live device session, and its bearer. Hand `auth_sessions` to `create_server`'s services and
//! send `bearer` as the `Authorization` header (or `token` as `?token=`).
use super::sessions::{AuthSessionStore, AuthSessionStoreOptions};
use orq_config_3::config_pkg::auth_sessions::AuthSessionKind;
use std::rc::Rc;

/// What [`test_auth_sessions`] answers.
#[derive(Clone)]
pub struct TestAuthSessions {
    pub auth_sessions: Rc<AuthSessionStore>,
    pub token: String,
    /// `Bearer <token>`.
    pub bearer: String,
}

/// A memory-only store with one device session.
pub async fn test_auth_sessions() -> TestAuthSessions {
    let auth_sessions = AuthSessionStore::new(AuthSessionStoreOptions::default());
    let issued = auth_sessions.create(AuthSessionKind::Device, "route test", None).await.expect("a memory-only store mints");
    TestAuthSessions { auth_sessions, bearer: format!("Bearer {}", issued.token), token: issued.token }
}

/// The 6-digit authenticator code for a base32 `secret` at `at_ms`, computed here from RFC 6238 independently of `totp.rs` (what an authenticator
/// app on the phone would show).
pub fn authenticator_code(secret: &str, at_ms: i64) -> String {
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits: String = secret.to_uppercase().chars().map(|char| format!("{:05b}", alphabet.find(char).expect("a base32 secret"))).collect();
    let key: Vec<u8> = bits.as_bytes().chunks_exact(8).map(|byte| byte.iter().fold(0, |value, bit| value << 1 | (bit - b'0'))).collect();
    let counter = at_ms.div_euclid(30_000).to_be_bytes();
    let mac = rt::crypto::hmac_sha1(key).update(counter).digest();
    let offset = usize::from(mac[19] & 0x0f);
    let word = u32::from_be_bytes([mac[offset], mac[offset + 1], mac[offset + 2], mac[offset + 3]]);
    format!("{:06}", (word & 0x7fff_ffff) % 1_000_000)
}
