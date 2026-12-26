//! Port of apps/daemon/src/agent-host/main.test.ts
//!
//! The composition root, booted for real on a throwaway appdir.
//!
//! Only what the wiring itself owns is asserted here: everything reachable through a seam belongs in that seam's own test. The store's sweep is exactly
//! such a case: the store owns the sweep and its 6 h interval, and the only thing that can prove the HOST asks for one at boot is a real boot.
use super::*;
use crate::agent_host::orchestration::testing::create_recording_logger;
use rt::fs::{FileTime, WatchOptions, sync};
use rt::testing::{TempDir, temp_dir};

/// No provider CLI on this host's PATH: the boot refresh must not probe the machine's real ones, whose probes outlived the test and wrote their temp
/// dirs back into the removed appdir.
fn host_env(appdir: &str, extra: &[(&str, &str)]) -> Env {
    let tmp = path::join(&[appdir, "tmp"]);
    let base = [("HOME", appdir), ("PATH", "/usr/bin:/bin"), ("ORQUESTER_APPDIR", appdir), ("TMPDIR", &tmp)];
    base.iter().chain(extra).map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

async fn boot(appdir: &TempDir, extra: &[(&str, &str)]) -> Result<Rc<AgentHost>> {
    start_agent_host(StartAgentHostOptions {
        appdir: Some(appdir.to_string()),
        env: Some(host_env(appdir, extra)),
        logger: Some(create_recording_logger()),
        ..Default::default()
    })
    .await
}

#[rt::test]
async fn sweeps_once_at_boot_so_a_restart_collects_what_accumulated_while_it_was_down() {
    let appdir = temp_dir("agent-host-boot-");
    let pending_dir = path::join(&[&agent_chat_dir(&appdir), "pending-attachments"]);
    sync::mkdir(&pending_dir, MkdirOptions::RECURSIVE).unwrap();

    // An upload whose connection died with the previous process. The store's own interval is 6 h, so a host restarted more often than that would never
    // collect this at all.
    let stale = path::join(&[&pending_dir, "attachment-1-abcdef.part"]);
    sync::write_file(&stale, "half an upload").unwrap();
    let old = FileTime::from((time::now_ms() - 6 * 60 * 60_000) as f64 / 1000.0);
    sync::utimes(&stale, old, old).unwrap();

    // …and one that is still fresh, which must survive.
    let fresh = path::join(&[&pending_dir, "attachment-2-fedcba.part"]);
    sync::write_file(&fresh, "an upload in flight").unwrap();

    let swept = Deferred::new();
    let watcher = {
        let swept = swept.clone();
        fs::watch(&pending_dir, WatchOptions::default(), move |event| {
            if event.filename == "attachment-1-abcdef.part" {
                swept.resolve(());
            }
        })
        .unwrap()
    };

    let host = boot(&appdir, &[]).await.unwrap();
    host.ready.clone().await.unwrap();
    swept.promise().await;
    assert!(!sync::exists(&stale));
    assert!(sync::exists(&fresh), "an upload still in flight is not collected");
    watcher.close();
    // `store.close()` runs here; a second stop must stay safe.
    host.stop().await.unwrap();
    host.stop().await.unwrap();
}

#[rt::test]
async fn refuses_to_boot_on_a_foreign_threads_file_it_cannot_read_or_parse_or_a_malformed_generation() {
    let appdir = temp_dir("agent-host-boot-");
    let socket = path::join(&[&appdir, "h.sock"]);
    let foreign = path::join(&[&appdir, "foreign.json"]);
    let refusal = async |extra: (&str, &str)| {
        let error = boot(&appdir, &[(AGENT_HOST_ENV.socket, &socket), extra]).await.err().expect("the boot is refused");
        error.message().to_owned()
    };
    // Named but missing: the host must not guess which threads are another's.
    let missing = refusal((AGENT_HOST_ENV.foreign_threads, &foreign)).await;
    assert!(missing.starts_with("The foreign-threads file ORQUESTER_AGENT_HOST_FOREIGN_THREADS names could not be read: ENOENT"), "{missing}");
    sync::write_file(&foreign, r#"{"threadIds":["ok","../escape"]}"#).unwrap();
    assert!(refusal((AGENT_HOST_ENV.foreign_threads, &foreign)).await.contains("foreign-threads file"));
    assert_eq!(
        refusal((AGENT_HOST_ENV.generation, "-1")).await,
        "ORQUESTER_AGENT_HOST_GENERATION must be a non-negative integer, not '-1'."
    );
    assert!(!sync::exists(&socket), "nothing was bound");
}
