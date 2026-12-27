//! Port of apps/daemon/src/machines/pairing/host-keys.ts
//!
//! Host keys as `ssh` itself records them: pairing lets `ssh` write the key it was offered into a throwaway known_hosts file (so `~/.ssh/config`
//! aliases, ports, `HostKeyAlias` and ProxyJump all resolve exactly as in the real run), then reads it back here.
use rt::{base64, crypto, re, str16};

/// One plain host-key line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnownHostKey {
    /// The known_hosts line, as `ssh` wrote it (host field, key type, base64 key).
    pub line: String,
    pub key_type: String,
    /// `SHA256:…`, as `ssh-keygen -lf` prints it.
    pub fingerprint: String,
}

/// `ssh-keygen -l`'s SHA256 fingerprint of a base64 public key blob.
pub fn ssh_fingerprint(base64_key: &str) -> String {
    let digest = crypto::sha256().update(base64::decode(base64_key)).digest_base64();
    format!("SHA256:{}", digest.trim_end_matches('='))
}

/// The plain host-key lines of a known_hosts file (no `@cert-authority` or `@revoked` markers).
pub fn parse_known_hosts(text: &str) -> Vec<KnownHostKey> {
    let key_types = re!(r"^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)|sk-ssh-ed25519@openssh\.com|sk-ecdsa-sha2-nistp256@openssh\.com)$");
    let mut keys = vec![];
    for line in text.split('\n').map(str16::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let [hosts, key_type, key, ..] = re!(r"\s+").split(line)[..] else { continue };
        if !key_types.test(key_type) || !re!(r"^[A-Za-z0-9+/]+={0,2}$").test(key) {
            continue;
        }
        keys.push(KnownHostKey { line: format!("{hosts} {key_type} {key}"), key_type: key_type.to_owned(), fingerprint: ssh_fingerprint(key) });
    }
    keys
}

/// Ed25519 first, then ECDSA, then RSA: the order OpenSSH prefers host keys in.
pub fn preferred_host_key(keys: &[KnownHostKey]) -> Option<&KnownHostKey> {
    keys.iter().min_by_key(|key| {
        if key.key_type.contains("ed25519") {
            0
        } else if key.key_type.contains("ecdsa") {
            1
        } else {
            2
        }
    })
}
