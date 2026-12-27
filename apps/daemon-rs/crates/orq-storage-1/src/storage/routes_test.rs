//! Port of apps/daemon/src/storage/routes.test.ts
//!
//! Route-level coverage for the storage status, scan and tree routes through inject: the `{ code, message }` refusals, request validation,
//! and the guard's annotations on the tree. The service is the real one with a fake scanner; nothing runs gdu.
use super::super::export_parser::{ParsedScan, PruneOptions, parse_gdu_export};
use super::super::gdu::{GduScanner, ScanCancelledError};
use super::super::scan_service::StorageScanServiceOptions;
use super::super::volumes::{VolumeInfo, VolumeSpace};
use super::*;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{StorageNodeActions, StorageNodeKind, StorageNodeProject, StorageScanState};
use rt::json::Value;
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Promise};
use std::cell::RefCell;

const EXPORT: &str = r#"[1,2,{"progname":"gdu","progver":"v5.39.0"},
[{"name":"/","asize":3000000,"dsize":3008192},
[{"name":"var","asize":3000000,"dsize":3004096},{"name":"cache.db","asize":3000000,"dsize":3000000}]]]"#;

fn allowed() -> StorageNodeActions {
    StorageNodeActions { confirm_delete: true, ..StorageNodeActions::default() }
}
fn refused() -> StorageNodeActions {
    let reason = Some("This is a system directory.".to_owned());
    StorageNodeActions { delete: reason.clone(), rename: reason, ..allowed() }
}
struct Guard;
impl StorageGuardPort for Guard {
    fn actions_for(&self, path: &str, _kind: StorageNodeKind) -> StorageNodeActions {
        if matches!(path, "/" | "/var") { refused() } else { allowed() }
    }
    fn project_for(&self, _path: &str) -> Option<StorageNodeProject> {
        None
    }
}

struct Harness {
    app: Fastify,
    service: Rc<StorageScanService>,
    scan_started: Promise<()>,
    scan: Rc<RefCell<Option<Deferred<Result<ParsedScan>>>>>,
    /// Settled by the next idle status.
    idle: Rc<RefCell<Option<Deferred<()>>>>,
    _base_dir: TempDir,
}
async fn harness(supported: bool, scanner: bool) -> Harness {
    let base_dir = temp_dir("storage-routes-");
    let started = Deferred::new();
    let scan_started = started.promise();
    let scan = Rc::<RefCell<Option<Deferred<Result<ParsedScan>>>>>::default();
    let idle = Rc::<RefCell<Option<Deferred<()>>>>::default();
    let (running, waiting) = (scan.clone(), idle.clone());
    let service = StorageScanService::new(StorageScanServiceOptions {
        base_dir: base_dir.path().to_owned(),
        supported: Some(supported),
        list_volumes: Some(Rc::new(|| {
            let volume = VolumeInfo {
                id: "/".to_owned(),
                mount_point: "/".to_owned(),
                device: "/dev/md2".to_owned(),
                fs_type: "ext4".to_owned(),
                total_bytes: Some(100_000_000),
                used_bytes: Some(4_000_000),
                free_bytes: Some(96_000_000),
            };
            Box::pin(async { Ok(vec![volume]) })
        })),
        volume_space: Some(Rc::new(|_| {
            let (total_bytes, used_bytes) = (Some(100_000_000_000), Some(4_000_000));
            Box::pin(async move { Ok(VolumeSpace { total_bytes, used_bytes, free_bytes: Some(96_000_000_000), inodes_used: Some(10) }) })
        })),
        locate_scanner: Some(Rc::new(move || {
            let found = scanner.then(|| GduScanner { path: "/usr/local/bin/gdu".to_owned(), version: Some("v5.39.0".to_owned()) });
            Box::pin(async { Ok(found) })
        })),
        run_scanner: Some(Rc::new(move |run| {
            let settle = Deferred::<Result<ParsedScan>>::new();
            let aborted = settle.clone();
            run.signal.on_abort(move |_| _ = aborted.reject(ScanCancelledError.into()));
            running.replace(Some(settle.clone()));
            started.resolve(());
            Box::pin(settle.promise())
        })),
        publish: Some(Rc::new(move |_, _, payload| {
            let status: StorageStatusResponse = rt::json::from_value(payload).unwrap();
            if status.scan == StorageScanState::Idle
                && let Some(idle) = waiting.take()
            {
                idle.resolve(());
            }
        })),
        ..StorageScanServiceOptions::default()
    });
    service.start().await.unwrap();
    let app = Fastify::default();
    register_storage_routes(&app, StorageRoutesDeps { service: service.clone(), guard: Rc::new(Guard) });
    Harness { app, service, scan_started, scan, idle, _base_dir: base_dir }
}
impl Harness {
    async fn inject(&self, request: impl Into<Inject>) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    async fn finish_scan(&self) {
        let idle = Deferred::new();
        self.idle.replace(Some(idle.clone()));
        let options = PruneOptions { min_keep_bytes: 1, ..PruneOptions::default() };
        let parsed = parse_gdu_export(Readable::from_chunks([EXPORT]), options).await;
        self.scan.take().unwrap().resolve(parsed);
        idle.promise().await;
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.service.dispose().await;
    }
}

fn scan(body: Value) -> Inject {
    Inject::post(storage_routes::SCAN).payload(body)
}
fn tree_at(query: &str) -> Inject {
    Inject::get(format!("{}{query}", storage_routes::TREE))
}
/// The status and the body's `code`.
fn outcome(response: &InjectResponse) -> (i64, String) {
    (response.status_code, response.json().unwrap()["code"].as_str().unwrap_or_default().to_owned())
}

/// off Linux the status says unsupported and every other route answers 501
#[rt::test]
async fn off_linux_the_status_says_unsupported_and_the_rest_answers_501() {
    let h = harness(false, true).await;
    let status = h.inject(storage_routes::STATUS).await;
    assert_eq!(status.status_code, 200);
    assert_eq!(status.json().unwrap()["supported"], false);
    for request in [scan(json!({ "volume": "/" })), Inject::delete(storage_routes::SCAN), tree_at("?volume=/")] {
        assert_eq!(outcome(&h.inject(request).await), (501, "STORAGE_UNSUPPORTED".to_owned()));
    }
    h.close().await;
}

/// without gdu a scan is refused as scanner missing
#[rt::test]
async fn without_gdu_a_scan_is_refused_as_scanner_missing() {
    let h = harness(true, false).await;
    let status = h.inject(storage_routes::STATUS).await.json().unwrap();
    assert_eq!(status["scanner"], json!({ "installed": false, "version": null, "path": null }));
    let response = h.inject(scan(json!({ "volume": "/" }))).await;
    assert_eq!(outcome(&response), (501, "STORAGE_SCANNER_MISSING".to_owned()));
    h.close().await;
}

/// bad requests are 400 and an unknown volume or unscanned volume 404
#[rt::test]
async fn bad_requests_are_400_and_an_unknown_or_unscanned_volume_404() {
    let h = harness(true, true).await;
    for (request, status, code) in [
        (scan(json!({})), 400, "INVALID_REQUEST"),
        (scan(json!({ "volume": "/nope" })), 404, "STORAGE_UNKNOWN_VOLUME"),
        (tree_at(""), 400, "INVALID_REQUEST"),
        (tree_at("?volume=/&depth=deep"), 400, "INVALID_REQUEST"),
        (tree_at("?volume=/&path=var"), 400, "INVALID_REQUEST"),
        (tree_at("?volume=/nope"), 404, "STORAGE_UNKNOWN_VOLUME"),
        (tree_at("?volume=/"), 404, "STORAGE_NO_SCAN"),
    ] {
        let url = request.url.clone();
        let response = h.inject(request).await;
        assert_eq!(outcome(&response), (status, code.to_owned()), "{url}");
        assert!(response.json().unwrap()["message"].is_string());
    }
    h.close().await;
}

/// scan, refuse a second, then read the tree with the guard's annotations
#[rt::test]
async fn scan_refuse_a_second_then_read_the_annotated_tree() {
    let h = harness(true, true).await;
    let started = h.inject(scan(json!({ "volume": "/" }))).await;
    assert_eq!(started.status_code, 200);
    assert_eq!(started.json().unwrap()["scan"]["state"], "scanning");
    h.scan_started.clone().await;
    let second = h.inject(scan(json!({ "volume": "/" }))).await;
    assert_eq!(outcome(&second), (409, "STORAGE_SCAN_RUNNING".to_owned()));
    h.finish_scan().await;

    let response = h.inject(tree_at("?volume=/&path=/var/&depth=1")).await;
    assert_eq!(response.status_code, 200);
    let tree: StorageTreeResponse = response.json_as().unwrap();
    assert_eq!(rt::json::to_value(&tree.ancestors), json!([{ "name": "/", "path": "/" }]));
    assert_eq!(tree.root.actions, Some(refused()));
    let children: Vec<_> = tree.root.children.iter().flatten().map(|c| (&*c.path, c.kind, c.actions.clone())).collect();
    assert_eq!(children, [("/var/cache.db", StorageNodeKind::File, Some(allowed()))]);
    let missing = h.inject(tree_at("?volume=/&path=/var/gone")).await;
    assert_eq!(outcome(&missing), (404, "STORAGE_PATH_NOT_FOUND".to_owned()));

    let cancelled = h.inject(Inject::delete(storage_routes::SCAN)).await;
    assert_eq!(cancelled.status_code, 200);
    assert_eq!(cancelled.json().unwrap()["scan"], json!({ "state": "idle" }));
    h.close().await;
}
