//! Port of apps/daemon/src/daemon-config.test.ts: no routine rewrite, and a boot that finds daemon.json emptied comes back on
//! the last good copy instead of crash-looping.
use super::*;
use orq_config_3::config_pkg::{ResolveDaemonPathsInput, resolve_daemon_paths};
use rt::fs::sync;
use rt::path::dirname;
use rt::testing::{TempDir, temp_dir};

fn env() -> Env {
    [("ORQUESTER_HTTP_ENABLED", "true"), ("ORQUESTER_HTTP_PASSWORD", "correct-horse-battery-staple")].map(|(name, value)| (name.into(), value.into())).into()
}
fn appdir() -> (TempDir, DaemonPaths) {
    let dir = temp_dir("orquester-daemon-config-");
    let path = dir.path().to_owned();
    let paths = resolve_daemon_paths(&ResolveDaemonPathsInput { home_dir: path.clone(), platform: "linux".into(), cwd: path.clone(), appdir: Some(path), env: Env::new() });
    (dir, paths)
}
#[track_caller]
fn text(path: &str) -> String {
    sync::read_file_to_string(path).unwrap()
}
fn write_config(paths: &DaemonPaths, content: &str) {
    sync::mkdir(&dirname(&paths.config_path), fs::MkdirOptions::RECURSIVE).unwrap();
    sync::write_file(&paths.config_path, content).unwrap();
}

/// a restart with the HTTP password in the environment leaves daemon.json as it was
#[rt::test]
async fn a_restart_leaves_daemon_json_as_it_was() {
    let (_dir, paths) = appdir();
    load_daemon_config(&paths, &env()).await.unwrap();
    let before = sync::stat(&paths.config_path).unwrap();

    load_daemon_config(&paths, &env()).await.unwrap();

    assert_eq!(sync::stat(&paths.config_path).unwrap().ino, before.ino);
}

/// a boot that finds daemon.json emptied restores the last good one and keeps the empty file aside
#[rt::test]
async fn an_emptied_daemon_json_is_restored() {
    let (_dir, paths) = appdir();
    write_config(&paths, r#"{"workspacesDir":"/srv/work","logsDir":"/srv/logs"}"#);
    let good = load_daemon_config(&paths, &env()).await.unwrap();
    let good_text = text(&paths.config_path);
    write_config(&paths, "");

    let restored = load_daemon_config(&paths, &env()).await.unwrap();

    assert_eq!(restored, good);
    assert_eq!(text(&paths.config_path), good_text);
    assert_eq!(text(&last_good_daemon_config_path(&paths.config_path)), good_text);
    let dir = dirname(&paths.config_path);
    let aside: Vec<String> = sync::readdir(&dir).unwrap().into_iter().filter(|name| name.starts_with("daemon.json.corrupt-")).collect();
    assert_eq!(aside.len(), 1);
    assert_eq!(text(&rt::path::join(&[&dir, &aside[0]])), "");
}

/// an unreadable daemon.json with no last good copy fails the boot and is left untouched
#[rt::test]
async fn an_unreadable_daemon_json_without_a_copy_fails_the_boot() {
    let (_dir, paths) = appdir();
    let typo = r#"{"transports":{"http":{"password":hunter22}}}"#;
    write_config(&paths, typo);

    let error = load_daemon_config(&paths, &env()).await.unwrap_err();

    assert!(error.message().contains("daemon.json is unreadable (not JSON)"), "{error}");
    assert_eq!(text(&paths.config_path), typo);
}

/// a plaintext password's hash is set behind what the file had (`http.passwordHash = …`); the next boot writes the schema's order (not in
/// the TypeScript tests)
#[rt::test]
async fn a_migrated_password_hash_stands_last_until_the_next_boot() {
    let (_dir, paths) = appdir();
    write_config(&paths, r#"{"workspacesDir":"/srv/work","logsDir":"/srv/logs","transports":{"http":{"fsRoot":"/srv","password":"correct-horse"}}}"#);
    let keys = || {
        let written = json::parse(&text(&paths.config_path)).unwrap();
        written["transports"]["http"].as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(" ")
    };
    load_daemon_config(&paths, &Env::new()).await.unwrap();
    assert_eq!(keys(), "enabled host port username fsRoot passwordHash");
    load_daemon_config(&paths, &Env::new()).await.unwrap();
    assert_eq!(keys(), "enabled host port username passwordHash fsRoot");
}
