//! Port of apps/daemon/src/daemon-config.ts: daemon.json at boot, the one file the daemon cannot start without.
//!
//! - Boot writes it only when its content changes (first run, a plaintext password to hash): a host whose env carries the HTTP
//!   password must not rewrite it on every restart.
//! - Every write is temp + fsync + rename, so a full disk or a power cut leaves the previous file, never an empty one.
//! - Every good boot keeps a copy beside it (`daemon.json.last-good`). A boot that finds daemon.json unreadable or missing moves
//!   the bad file aside and restores that copy instead of crash-looping.
use crate::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_config_3::config_pkg::{DaemonConfig, DaemonPaths, create_default_daemon_config, parse_daemon_config};
use rt::json::{self, Map, Value};
use rt::{Env, Error, bcrypt, console, date, fs};
use serde_json::json;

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
    let http = &mut config.transports.http;
    if let Some(password) = json::non_empty(http.password.as_deref()) {
        if json::non_empty(http.password_hash.as_deref()).is_none() {
            let hash = hash_password(password)?;
            http.note_keys();
            http.password_hash = Some(hash);
        }
        http.password = None;
    }
    Ok(())
}

/// Read daemon.json over the defaults of `env`, restore the last good copy when it is unreadable or missing, and write back
/// what changed. An error when it is unreadable and there is no good copy: the file is left untouched.
pub async fn load_daemon_config(paths: &DaemonPaths, env: &Env) -> rt::Result<DaemonConfig> {
    let config_path = &paths.config_path;
    let defaults = create_default_daemon_config(env)?;
    let last_good = last_good_daemon_config_path(config_path);
    let mut on_disk = read_text_or_null(config_path).await?;

    let mut config = match &on_disk {
        None => match read_last_good(&last_good, &defaults).await {
            Some(restored) => {
                console::error(&format!("daemon.json is missing; restoring {last_good}."));
                restored
            }
            None => defaults,
        },
        Some(raw) => match parse_from_disk(raw, &defaults) {
            Ok(config) => config,
            Err(error) => {
                let reason = error.message();
                let Some(restored) = read_last_good(&last_good, &defaults).await else {
                    return Err(Error::new(format!("daemon.json is unreadable ({reason}) and {last_good} is missing or unreadable; fix daemon.json by hand.")));
                };
                let aside = format!("{config_path}.corrupt-{}", rt::re!("[:.]", "g").replace(&date::now_iso(), "-"));
                console::error(&match fs::rename(config_path, &aside).await {
                    Ok(()) => format!("daemon.json is unreadable ({reason}); moved it to {aside} and restored {last_good}."),
                    Err(move_error) => format!("daemon.json is unreadable ({reason}); restoring {last_good} over it (could not move it aside: {move_error})."),
                });
                on_disk = None;
                restored
            }
        },
    };

    migrate_http_password(&mut config)?;
    let text = serialize(&config);
    let durable = WriteFileAtomicOptions { durable: true };
    if on_disk.as_ref() != Some(&text) {
        // Not fatal: the daemon runs on the config in memory, and the previous file (or the last-good copy) is still there for
        // the next boot.
        if let Err(error) = write_file_atomic(config_path, &text, 0o600, true, durable).await {
            console::error(&format!("Failed to write daemon.json; running on the config in memory: {error}"));
        }
    }
    if read_text_or_null(&last_good).await.unwrap_or(None).as_ref() != Some(&text)
        && let Err(error) = write_file_atomic(&last_good, &text, 0o600, false, durable).await
    {
        console::warn(&format!("Failed to refresh {last_good}: {error}"));
    }
    Ok(config)
}

fn parse_from_disk(raw: &str, defaults: &DaemonConfig) -> rt::Result<DaemonConfig> {
    let from_disk = json::parse(raw)?;
    if from_disk.is_null() {
        return Err(Error::type_error("Cannot read properties of null (reading 'transports')"));
    }
    let mut http = json::to_value(&defaults.transports.http).as_object().cloned().unwrap_or_default();
    if let Some(on_disk) = json::get(&from_disk, &["transports", "http"]) {
        json::spread(&mut http, on_disk);
    }
    let mut document: Map<String, Value> = json::to_value(defaults).as_object().cloned().unwrap_or_default();
    json::spread(&mut document, &from_disk);
    document.insert("transports".into(), json!({ "http": http }));
    parse_daemon_config(&document.into())
}

async fn read_last_good(path: &str, defaults: &DaemonConfig) -> Option<DaemonConfig> {
    let raw = read_text_or_null(path).await.ok()??;
    parse_from_disk(&raw, defaults).ok()
}

fn serialize(config: &DaemonConfig) -> String {
    format!("{}\n", json::stringify_pretty(config, 2))
}

async fn read_text_or_null(path: &str) -> rt::Result<Option<String>> {
    match fs::read_file_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.code() == Some("ENOENT") => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "daemon_config_test.rs"]
mod daemon_config_test;
