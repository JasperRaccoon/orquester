//! Port of apps/daemon/src/known-hosts.ts
use indexmap::IndexSet;
use rt::abort::AbortSignal;
use rt::fetch::RequestInit;
use rt::fs::{self, WriteFileOptions};
use rt::{Result, path, str16};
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
    let mut out = IndexSet::new();
    for raw_line in text.split('\n') {
        let line = str16::trim(raw_line);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields = rt::re!(r"\s+").split(line);
        let &[host_field, key_type, key_data, ..] = fields.as_slice() else { continue };
        if !KEY_TYPES.contains(&key_type) || !rt::re!(r"^[A-Za-z0-9+/]{40,}={0,2}$").test(key_data) {
            continue;
        }
        if !host_field.split(',').any(|name| CLOUD_SSH_HOSTS.contains(&name.to_lowercase().as_str())) {
            continue;
        }
        out.insert(format!("{CLOUD_HOST_FIELD} {key_type} {key_data}"));
    }
    out.into_iter().collect()
}

/// Append the lines that are not already present, verbatim.
async fn append_missing(path: &str, lines: &[impl AsRef<str>]) -> Result<()> {
    let existing = fs::read_file_to_string(path).await.unwrap_or_default();
    let present: IndexSet<&str> = existing.split('\n').collect();
    let missing: String = lines.iter().map(AsRef::as_ref).filter(|line| !present.contains(line)).map(|line| format!("{line}\n")).collect();
    if !missing.is_empty() {
        fs::append_file(path, missing).await?;
    }
    Ok(())
}

/// Best-effort refresh of the Cloud pins from Atlassian's published list, so a host-key rotation lands here without a daemon release. Only
/// ever *adds* lines (never removes), and only over a CA-validated TLS connection to bitbucket.org. The caller ignores failures (offline
/// host, HTML change, timeout).
async fn refresh_known_hosts(keys_dir: String) -> Result<()> {
    let init = RequestInit {
        headers: [("Accept", "text/plain"), ("User-Agent", "orquester")].into(),
        signal: Some(AbortSignal::timeout(5000)),
        ..Default::default()
    };
    let response = rt::fetch(KNOWN_HOSTS_SOURCE_URL, init).await?;
    if !response.ok() {
        return Ok(());
    }
    let lines = parse_known_hosts_document(&response.text().await?);
    if lines.is_empty() {
        return Ok(());
    }
    append_missing(&path::join(&[&keys_dir, "known_hosts"]), &lines).await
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
pub async fn ensure_known_hosts(keys_dir: &str, options: EnsureKnownHostsOptions) -> Result<String> {
    let path = path::join(&[keys_dir, "known_hosts"]);
    if fs::read_file_to_string(&path).await.is_err() {
        fs::write_file_with(&path, "", WriteFileOptions { mode: 0o600, ..Default::default() }).await?;
    }
    append_missing(&path, &KNOWN_HOSTS_SEED).await?;
    fs::chmod(&path, 0o600).await?;
    if options.refresh != Some(false) && !REFRESH_STARTED.replace(true) {
        // Never blocks a clone/push: the pinned seed already covers today's keys.
        rt::spawn(refresh_known_hosts(keys_dir.to_owned())).detach();
    }
    Ok(path)
}

#[cfg(test)]
#[path = "known_hosts_test.rs"]
mod known_hosts_test;
