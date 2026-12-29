//! app.json, remotes.json and daemon.json as the daemon reads and writes them.
use super::ResolvedPaths;
use orq_config_3::config_pkg::{
    AppConfig, DaemonConfig, RemotesConfig, create_default_app_config, create_default_remotes_config, parse_app_config, parse_remotes_config,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::fs::MkdirOptions;
use rt::json::Value;
use rt::{Error, Promise, Result, fs, json};
use std::cell::RefCell;
use std::future::Future;

async fn read_json(file: &str) -> Result<Value> {
    json::parse(&fs::read_file_to_string(file).await?)
}

/// app.json; a missing or unreadable one is the defaults.
pub(super) async fn read_app_config_file(file: &str) -> AppConfig {
    match read_json(file).await.and_then(|value| parse_app_config(&value)) {
        Ok(config) => config,
        Err(_) => create_default_app_config(),
    }
}

/// remotes.json; a missing or unreadable one is the defaults.
pub(super) async fn read_remotes_file(file: &str) -> RemotesConfig {
    match read_json(file).await.and_then(|value| parse_remotes_config(&value)) {
        Ok(config) => config,
        Err(_) => create_default_remotes_config(),
    }
}

/// Persist JSON state atomically and durably: a sibling temp file, fsynced, then renamed over the target. A crash, a power cut or a full
/// disk mid-write leaves the old content. An existing file keeps its mode; a new one lands at 0644.
pub(super) async fn write_json_file(file: &str, value: &Value) -> Result<()> {
    let text = format!("{}\n", json::stringify_pretty(value, 2));
    write_file_atomic(file, &text, 0o644, true, WriteFileAtomicOptions { durable: true }).await
}

/// Start `task` once everything queued on `queue` ended, whatever it answered, and queue it there.
pub(super) fn run_after<T: Clone + 'static>(
    queue: &'static std::thread::LocalKey<RefCell<Promise<()>>>,
    task: impl Future<Output = Result<T>> + 'static,
) -> Promise<Result<T>> {
    let before = queue.with_borrow(Clone::clone);
    let run = rt::spawn(async move {
        before.await;
        task.await
    });
    let ended = run.clone();
    let tail = rt::spawn(async move {
        let _ = ended.await;
    });
    queue.replace(tail);
    run
}

/// Run `task` after every queued write of daemon.json. Both writers (the full `PUT /api/config/daemon` and the protect-archived toggle)
/// share this queue, on both transports: unserialized, the toggle's stale copy could revert a config save on disk while memory keeps
/// the new value. The task runs to its end even if the caller goes away.
pub(super) async fn queue_daemon_config_write<T: Clone + 'static>(task: impl Future<Output = Result<T>> + 'static) -> Result<T> {
    thread_local!(static QUEUE: RefCell<Promise<()>> = RefCell::new(Promise::resolved(())));
    let run = run_after(&QUEUE, task);
    run.await
}

/// Run `task` after every queued save of app.json: each merges its fields onto the file, so of two at once the later would drop the
/// other's. The task runs to its end even if the caller goes away.
pub(super) async fn queue_app_config_write<T: Clone + 'static>(task: impl Future<Output = Result<T>> + 'static) -> Result<T> {
    thread_local!(static QUEUE: RefCell<Promise<()>> = RefCell::new(Promise::resolved(())));
    let run = run_after(&QUEUE, task);
    run.await
}

/// Fails when HTTP is enabled without a password.
pub(super) fn validate_transport_config(config: &DaemonConfig) -> Result<()> {
    if config.transports.http.enabled && json::non_empty(config.transports.http.password_hash.as_deref()).is_none() {
        return Err(Error::new("HTTP transport requires a password (ORQUESTER_HTTP_PASSWORD or transports.http.password in daemon.json)."));
    }
    Ok(())
}

/// Create the daemon's directories (keys, browser profiles and desktops' runtime dirs at 0700).
pub(super) async fn prepare_dirs(resolved: &ResolvedPaths) -> Result<()> {
    let private = MkdirOptions { mode: 0o700, ..MkdirOptions::RECURSIVE };
    fs::mkdir(&resolved.daemon_dir, MkdirOptions::RECURSIVE).await?;
    fs::mkdir(&resolved.logs_dir(), MkdirOptions::RECURSIVE).await?;
    fs::mkdir(&resolved.workspaces_dir(), MkdirOptions::RECURSIVE).await?;
    fs::mkdir(&resolved.keys_dir, private.clone()).await?;
    fs::mkdir(&resolved.browser_profiles_dir, private.clone()).await?;
    fs::mkdir(&resolved.desktops_runtime_dir, private).await?;
    fs::chmod(&resolved.desktops_runtime_dir, 0o700).await
}

/// `config` as it may leave the daemon: the username and the password hash masked, the fs root left out.
pub(super) fn sanitize_daemon_config(config: &DaemonConfig) -> DaemonConfig {
    // The hash is no bearer but an offline-crackable copy of the password, and the username is withheld as /api/auth/info withholds it.
    // Both are masked with a sentinel the schema accepts as a string; the fs root is server-internal.
    const MASK: &str = "********";
    let mut masked = config.clone();
    let http = &mut masked.transports.http;
    http.username = MASK.to_owned();
    http.password = None;
    http.password_hash = json::non_empty(http.password_hash.as_deref()).map(|_| MASK.to_owned());
    http.fs_root = None;
    masked
}
