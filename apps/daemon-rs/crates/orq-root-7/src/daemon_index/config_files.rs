//! app.json, remotes.json and daemon.json as the daemon reads and writes them.
#![allow(dead_code)] // until the bodies that call these land
use super::ResolvedPaths;
use orq_config_3::config_pkg::{AppConfig, DaemonConfig, RemotesConfig};
use rt::Result;
use rt::json::Value;
use std::future::Future;

/// app.json; a missing or unreadable one is the defaults.
pub(super) async fn read_app_config_file(file: &str) -> AppConfig {
    let _ = file;
    todo!()
}

/// remotes.json; a missing or unreadable one is the defaults.
pub(super) async fn read_remotes_file(file: &str) -> RemotesConfig {
    let _ = file;
    todo!()
}

/// Persist JSON state atomically and durably: a sibling temp file, fsynced, then renamed over the target. A crash, a power cut or a full
/// disk mid-write leaves the old content. An existing file keeps its mode; a new one lands at 0644.
pub(super) async fn write_json_file(file: &str, value: &Value) -> Result<()> {
    let _ = (file, value);
    todo!()
}

/// Run `task` after every queued write of daemon.json. Both writers (the full `PUT /api/config/daemon` and the protect-archived toggle)
/// share this queue, on both transports: unserialized, the toggle's stale copy could revert a config save on disk while memory keeps
/// the new value. The task runs to its end even if the caller goes away.
pub(super) async fn queue_daemon_config_write<T: Clone + 'static>(task: impl Future<Output = Result<T>> + 'static) -> Result<T> {
    drop(task);
    todo!()
}

/// Fails when HTTP is enabled without a password.
pub(super) fn validate_transport_config(config: &DaemonConfig) -> Result<()> {
    let _ = config;
    todo!()
}

/// Create the daemon's directories (keys, browser profiles and desktops' runtime dirs at 0700).
pub(super) async fn prepare_dirs(resolved: &ResolvedPaths) -> Result<()> {
    let _ = resolved;
    todo!()
}

/// `config` as it may leave the daemon: the username and the password hash masked, the fs root left out.
pub(super) fn sanitize_daemon_config(config: &DaemonConfig) -> DaemonConfig {
    let _ = config;
    todo!()
}
