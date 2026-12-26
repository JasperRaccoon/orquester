//! Port of apps/daemon/src/machines/pairing/host-keys.ts
//!
//! Host keys as `ssh` itself records them: pairing lets `ssh` write the key it was offered into a throwaway known_hosts file (so `~/.ssh/config`
//! aliases, ports, `HostKeyAlias` and ProxyJump all resolve exactly as in the real run), then reads it back here.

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
    todo!()
}

/// The plain host-key lines of a known_hosts file (no `@cert-authority` or `@revoked` markers).
pub fn parse_known_hosts(text: &str) -> Vec<KnownHostKey> {
    todo!()
}

/// Ed25519 first, then ECDSA, then RSA: the order OpenSSH prefers host keys in.
pub fn preferred_host_key(keys: &[KnownHostKey]) -> Option<&KnownHostKey> {
    todo!()
}
