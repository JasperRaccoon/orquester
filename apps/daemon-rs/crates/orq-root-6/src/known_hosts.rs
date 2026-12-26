//! Port of apps/daemon/src/known-hosts.ts
use std::cell::Cell;

/// The two Cloud SSH hostnames one pinned line must cover.
const CLOUD_SSH_HOSTS: [&str; 2] = ["bitbucket.org", "ssh.bitbucket.org"];
/// known_hosts host field that matches both Cloud SSH hostnames.
const CLOUD_HOST_FIELD: &str = "bitbucket.org,ssh.bitbucket.org";

/// Key types Bitbucket serves; anything else in the published doc is ignored.
const KEY_TYPES: [&str; 5] = ["ssh-rsa", "ssh-ed25519", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"];

/// Where Atlassian publishes the Bitbucket Cloud host keys (best-effort refresh).
const KNOWN_HOSTS_SOURCE_URL: &str = "https://bitbucket.org/site/ssh";

/// Bitbucket Cloud host keys as served by <https://bitbucket.org/site/ssh> (post-2023 rotation; verified 2026-08-03). Each line names BOTH
/// hostnames ([`CLOUD_HOST_FIELD`]): every clone/push/probe Orquester makes targets `ssh.bitbucket.org` (the legacy `bitbucket.org` SSH
/// endpoint is retired 2026-11-12), and OpenSSH matches known_hosts on the hostname it connects to: a bitbucket.org-only pin would never
/// apply and the first connection would be a plain TOFU. DC hosts (unpublished, regenerable) are TOFU'd via
/// StrictHostKeyChecking=accept-new into this same file.
const KNOWN_HOSTS_SEED: [&str; 3] = [
    "bitbucket.org,ssh.bitbucket.org ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQDQeJzhupRu0u0cdegZIa8e86EG2qOCsIsD1Xw0xSeiPDlCr7kq97NLmMbpKTX6Esc30NuoqEEHCuc7yWtwp8dI76EEEB1VqY9QJq6vk+aySyboD5QF61I/1WeTwu+deCbgKMGbUijeXhtfbxSxm6JwGrXrhBdofTsbKRUsrN1WoNgUa8uqN1Vx6WAJw1JHPhglEGGHea6QICwJOAr/6mrui/oB7pkaWKHj3z7d1IC4KWLtY47elvjbaTlkN04Kc/5LFEirorGYVbt15kAUlqGM65pk6ZBxtaO3+30LVlORZkxOh+LKL/BvbZ/iRNhItLqNyieoQj/uh/7Iv4uyH/cV/0b4WDSd3DptigWq84lJubb9t/DnZlrJazxyDCulTmKdOR7vs9gMTo+uoIrPSb8ScTtvw65+odKAlBj59dhnVp9zd7QUojOpXlL62Aw56U4oO+FALuevvMjiWeavKhJqlR7i5n9srYcrNV7ttmDw7kf/97P5zauIhxcjX+xHv4M=",
    "bitbucket.org,ssh.bitbucket.org ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBPIQmuzMBuKdWeF4+a2sjSSpBK0iqitSQ+5BM9KhpexuGt20JpTVM7u5BDZngncgrqDMbWdxMWWOGtZ9UgbqgZE=",
    "bitbucket.org,ssh.bitbucket.org ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIIazEu89wgQZ4bqs3d63QSMzYVa0MuJ2e2gKTKqu+UUO",
];

thread_local! {
    /// One refresh attempt per daemon process: this runs on git/ssh hot paths.
    static REFRESH_STARTED: Cell<bool> = const { Cell::new(false) };
}

/// Extract known_hosts lines for the Bitbucket Cloud SSH hosts out of the published host-key document, normalizing every accepted line to
/// the `bitbucket.org,ssh.bitbucket.org <type> <key>` form (and deduping).
///
/// Deliberately strict: only the two Cloud hostnames, only known key types, only base64-looking key material. The document is HTML-wrapped
/// in some responses and must never be able to inject an entry for another host.
pub fn parse_known_hosts_document(text: &str) -> Vec<String> {
    todo!()
}

/// Options of [`ensure_known_hosts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnsureKnownHostsOptions {
    /// `Some(false)` keeps the call off the network (tests, and any caller that must not touch it).
    pub refresh: Option<bool>,
}

/// Creates/seeds the daemon-owned `<keys_dir>/known_hosts` (0600) with the pinned Bitbucket Cloud host keys. Idempotent: it only appends
/// seed lines that are not already present, so TOFU entries appended by ssh (`StrictHostKeyChecking=accept-new`, e.g. a DC host on a
/// non-22 port) survive.
///
/// Also kicks off a once-per-process, fire-and-forget refresh from Atlassian's published key list. Returns the file path.
pub async fn ensure_known_hosts(keys_dir: &str, options: EnsureKnownHostsOptions) -> rt::Result<String> {
    todo!()
}
