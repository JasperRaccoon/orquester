//! Port of apps/daemon/src/storage/gdu.test.ts
//!
//! Integration: the real gdu binary (found as the daemon finds it: <appdir>/bin, PATH, /usr/local/bin) scans a temp dir end to end through
//! the scan service. A test returns early where TS skips it: when gdu is not installed.
use super::super::scan_service::{StorageScanService, StorageScanServiceOptions};
use super::super::tree::SubtreeQuery;
use super::super::types::StorageGuardPort;
use super::super::volumes::{VolumeInfo, VolumeSpace, volume_space};
use super::*;
use orq_api_5::api_pkg::{StorageNodeActions, StorageNodeKind, StorageNodeProject, StorageScanState, StorageStatusResponse};
use orq_config_3::config_pkg::storage_scans_dir;
use rt::abort::AbortController;
use rt::testing::{TempDir, temp_dir};

struct Allowed;
impl StorageGuardPort for Allowed {
    fn actions_for(&self, _path: &str, _kind: StorageNodeKind) -> StorageNodeActions {
        StorageNodeActions::default()
    }
    fn project_for(&self, _path: &str) -> Option<StorageNodeProject> {
        None
    }
}

fn fixture() -> (TempDir, TempDir) {
    let base_dir = temp_dir("storage-gdu-appdir-");
    let root = temp_dir("storage-gdu-root-");
    root.write("data/big.bin", rt::crypto::random_bytes(3 * 1024 * 1024));
    fs::sync::mkdir(&root.join("data/nested"), fs::MkdirOptions::RECURSIVE).unwrap();
    fs::sync::link(&root.join("data/big.bin"), &root.join("data/nested/same.bin")).unwrap();
    root.write("data/q\"uo\nte <&> \u{1F600}.txt", "x");
    fs::sync::symlink("/etc", &root.join("link")).unwrap();
    root.write("locked/secret", "s");
    fs::sync::chmod(&root.join("locked"), 0o000).unwrap();
    (base_dir, root)
}

fn du_bytes(path: &str) -> i64 {
    let result = process::spawn_sync("du", &["-s", "-B1", path], SpawnSyncOptions::default()).unwrap();
    result.stdout_text().split('\t').next().unwrap().parse().unwrap()
}

fn volumes_of(root: &str) -> Option<Rc<dyn Fn() -> rt::LocalBoxFuture<'static, Result<Vec<VolumeInfo>>>>> {
    let volume = VolumeInfo {
        id: root.to_owned(),
        mount_point: root.to_owned(),
        device: "/dev/test".to_owned(),
        fs_type: "ext4".to_owned(),
        ..VolumeInfo::default()
    };
    Some(Rc::new(move || {
        let volumes = vec![volume.clone()];
        Box::pin(async move { Ok(volumes) })
    }))
}

/// A `publish` that settles the promise with the first status `matches` takes.
fn first_status(matches: fn(&StorageStatusResponse) -> bool) -> (Option<Rc<dyn Fn(&str, &str, Value)>>, Promise<StorageStatusResponse>) {
    let found = Deferred::new();
    let status = found.promise();
    let publish = move |_: &str, _: &str, payload: Value| {
        let status: StorageStatusResponse = json::from_value(payload).unwrap();
        if matches(&status) {
            found.resolve(status);
        }
    };
    (Some(Rc::new(publish)), status)
}

/// gdu scans a directory end to end: totals match du, hard links count once, unreadable dirs are flagged
#[rt::test]
async fn gdu_scans_a_directory_end_to_end() {
    let (base_dir, root) = fixture();
    if resolve_gdu_binary(&base_dir, None).is_none() {
        return;
    }
    let as_root = process::getuid() == 0;
    // The first idle status is the one published once the (no) saved scans are loaded.
    let (publish, idle) = first_status(|status| {
        status.scan == StorageScanState::Idle && (status.volumes.iter().any(|volume| volume.last_scan.is_some()) || status.last_error.is_some())
    });
    let scanned = root.path().to_owned();
    let service = StorageScanService::new(StorageScanServiceOptions {
        base_dir: base_dir.path().to_owned(),
        list_volumes: volumes_of(&root),
        // The temp dir is not a whole filesystem: its disk's "used" would all read as unaccounted.
        volume_space: Some(Rc::new(move |path| {
            let path = (path != scanned).then(|| path.to_owned());
            Box::pin(async move {
                Ok(match path {
                    Some(path) => volume_space(&path).await,
                    None => VolumeSpace::default(),
                })
            })
        })),
        publish,
        ..StorageScanServiceOptions::default()
    });
    service.start().await.unwrap();
    let started = service.start_scan(&root, None).await.unwrap();
    assert!(rt::re!(r"^v\d+\.\d+").test(started.scanner.version.as_deref().unwrap_or_default()));
    let status = idle.await;
    assert_eq!(status.last_error, None);
    let summary = status.volumes[0].last_scan.clone().unwrap();
    assert_eq!(Some(summary.scanner_version), started.scanner.version);
    assert_eq!(summary.scanned_bytes, du_bytes(&root));
    // root, data, nested, big.bin, same.bin, the quoted file, link, locked (its file unseen).
    assert_eq!(summary.items, if as_root { 9 } else { 8 });
    if !as_root {
        assert_eq!(summary.unreadable_dirs, 1);
    }
    // gdu's export was removed once parsed; only the saved scan is left.
    let left = fs::readdir(&storage_scans_dir(&base_dir)).await.unwrap();
    assert_eq!(left, [format!("scan-{}.json", rt::uri::encode_uri_component(&root))]);

    let tree = service.tree(&root, SubtreeQuery { path: None, depth: Some(3), guard: Rc::new(Allowed) }).await.unwrap();
    let data = tree.root.children.iter().flatten().find(|child| child.name == "data").unwrap();
    assert_eq!(data.path, format!("{root}/data"));
    let children = data.children.as_ref().unwrap();
    let big = children.iter().find(|child| child.name == "big.bin").unwrap();
    assert_eq!(big.apparent_bytes, 3 * 1024 * 1024);
    // The second link (in nested/) costs nothing: nested is just its own block.
    let nested = children.iter().find(|child| child.name == "nested");
    assert!(nested.is_none_or(|nested| nested.size_bytes < 1024 * 1024));
    if !as_root {
        // Kept in the saved scan though tiny, so the map can flag it when zoomed in.
        let query = SubtreeQuery { path: Some(format!("{root}/locked")), depth: None, guard: Rc::new(Allowed) };
        assert_eq!(service.tree(&root, query).await.unwrap().root.unreadable, Some(true));
    }
    service.dispose().await;
}

/// an aborted gdu run rejects as cancelled
#[rt::test]
async fn an_aborted_gdu_run_rejects_as_cancelled() {
    let (base_dir, root) = fixture();
    let Some(bin) = resolve_gdu_binary(&base_dir, None) else { return };
    let controller = AbortController::new();
    let run = rt::spawn(run_gdu_export(GduExportRun {
        bin,
        root: root.path().to_owned(),
        out_file: base_dir.join("cancelled.export.json"),
        cwd: base_dir.path().to_owned(),
        signal: Some(controller.signal()),
        ..GduExportRun::default()
    }));
    controller.abort();
    assert!(run.await.unwrap_err().is::<ScanCancelledError>());
}

/// a gdu --version that failed is asked again instead of reading as not installed
#[rt::test]
async fn a_gdu_version_that_failed_is_asked_again() {
    let base_dir = temp_dir("storage-gdu-appdir-");
    // Fails the first time it is asked, answers after that (the binary itself is unchanged).
    let asked = base_dir.join("asked");
    let script = format!("#!/bin/sh\nif [ -e '{asked}' ]; then printf 'Version:\\t v5.39.0\\n'; exit 0; fi\n: > '{asked}'\nexit 1\n");
    let bin_dir = app_bin_dir(&base_dir);
    fs::sync::mkdir(&bin_dir, fs::MkdirOptions::RECURSIVE).unwrap();
    install(&rt::path::join(&[&bin_dir, "gdu"]), &script);
    let probe = GduProbe::new(GduProbeOptions { base_dir: base_dir.path().to_owned(), path: None });
    assert_eq!(probe.locate().await.unwrap().version, None);
    assert_eq!(probe.locate().await.unwrap().version.as_deref(), Some("v5.39.0"));
}

/// Writes an executable through another process: one that forks here meanwhile never holds it open for writing (ETXTBSY).
fn install(file: &str, script: &str) {
    let options = SpawnSyncOptions { input: Some(script.as_bytes().to_vec()), ..SpawnSyncOptions::default() };
    let written = process::spawn_sync("/bin/sh", &["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh", file], options).unwrap();
    assert_eq!(written.status, Some(0));
}

/// a gdu a dead daemon left running is killed when the next daemon starts
#[rt::test]
async fn a_gdu_a_dead_daemon_left_running_is_killed_when_the_next_starts() {
    let base_dir = temp_dir("storage-gdu-appdir-");
    let root = temp_dir("storage-gdu-root-");
    let tools = temp_dir("storage-gdu-tools-");
    // A stand-in gdu that says when it runs, then runs until killed.
    let running = tools.join("running");
    assert_eq!(process::spawn_sync("mkfifo", &[&running], SpawnSyncOptions::default()).unwrap().status, Some(0));
    let fake = tools.join("gdu");
    install(&fake, &format!("#!/bin/sh\necho running > '{running}'\nexec sleep infinity\n"));
    let scanner = GduScanner { path: fake, version: Some("v5.39.0".to_owned()) };
    let options = StorageScanServiceOptions {
        base_dir: base_dir.path().to_owned(),
        supported: Some(true),
        list_volumes: volumes_of(&root),
        volume_space: Some(Rc::new(|path| {
            let path = path.to_owned();
            Box::pin(async move { Ok(volume_space(&path).await) })
        })),
        locate_scanner: Some(Rc::new(move || {
            let scanner = scanner.clone();
            Box::pin(async move { Ok(Some(scanner)) })
        })),
        ..StorageScanServiceOptions::default()
    };
    let (publish, scan_ended) = first_status(|status| status.scan == StorageScanState::Idle && status.last_error.is_some());
    let crashed = StorageScanService::new(StorageScanServiceOptions { publish, ..options.clone() });
    crashed.start().await.unwrap();
    let gdu_running = rt::spawn(async move { fs::read_file_to_string(&running).await });
    crashed.start_scan(&root, None).await.unwrap();
    gdu_running.await.unwrap();

    // The first daemon never stopped its scan (as after a SIGKILL); the next one starts.
    let next = StorageScanService::new(options);
    next.start().await.unwrap();
    let error = scan_ended.await.last_error.unwrap();
    assert!(error.message.contains("killed by SIGKILL"), "{}", error.message);
    assert_eq!(fs::readdir(&storage_scans_dir(&base_dir)).await.unwrap(), Vec::<String>::new());
    crashed.dispose().await;
    next.dispose().await;
}
