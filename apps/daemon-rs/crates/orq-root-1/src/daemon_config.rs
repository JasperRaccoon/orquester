//! Port of apps/daemon/src/daemon-config.ts: daemon.json at boot, the one file the daemon cannot start without.
//!
//! - Boot writes it only when its content changes (first run, a plaintext password to hash): a host whose env carries the HTTP
//!   password must not rewrite it on every restart.
//! - Every write is temp + fsync + rename, so a full disk or a power cut leaves the previous file, never an empty one.
//! - Every good boot keeps a copy beside it (`daemon.json.last-good`). A boot that finds daemon.json unreadable or missing moves
//!   the bad file aside and restores that copy instead of crash-looping.
use orq_config_3::config_pkg::{DaemonConfig, DaemonPaths};
use rt::{Env, bcrypt};

/// The copy of the last config that booted.
pub fn last_good_daemon_config_path(config_path: &str) -> String {
    format!("{config_path}.last-good")
}

/// bcrypt-hash a plaintext password (stable hash persisted at rest). Cost 12 slows offline cracking if a hash ever leaks; it
/// runs only at password-set and client-side login, so per-request auth stays cheap.
pub fn hash_password(plaintext: &str) -> rt::Result<String> {
    bcrypt::hash_sync(plaintext, bcrypt::gen_salt_sync(12))
}

/// Migrate a legacy/env plaintext `password` into a bcrypt `password_hash` and drop the plaintext.
pub fn migrate_http_password(config: &mut DaemonConfig) -> rt::Result<()> {
    todo!()
}

/// Read daemon.json over the defaults of `env`, restore the last good copy when it is unreadable or missing, and write back
/// what changed. An error when it is unreadable and there is no good copy: the file is left untouched.
pub async fn load_daemon_config(paths: &DaemonPaths, env: &Env) -> rt::Result<DaemonConfig> {
    todo!()
}
