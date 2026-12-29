//! Port of apps/daemon/src/storage/action-routes.test.ts
use super::super::guard::{MountPoint, StorageGuardConfig, create_storage_guard};
use super::*;
use async_trait::async_trait;
use fastify::{Inject, InjectResponse};
use orq_root_2::zip::resolve_zip_tool;
use rt::fs::MkdirOptions;
use rt::fs::sync::{chmod, exists, link, mkdir, read_file, read_file_to_string, readdir, realpath, symlink, write_file};
use rt::testing::{TempDir, temp_dir};

type Calls = Rc<RefCell<Vec<String>>>;

struct FakeTree(Calls);
#[async_trait(?Send)]
impl StorageTreeMutations for FakeTree {
    fn size_of(&self, path: &str) -> i64 {
        self.0.borrow_mut().push(format!("sizeOf {path}"));
        4096
    }
    async fn apply_delete(&self, path: &str) -> Result<()> {
        self.0.borrow_mut().push(format!("applyDelete {path}"));
        Ok(())
    }
    /// Reports which of the fixture's entries under `path` it was told are gone.
    async fn apply_partial_delete(&self, path: &str, exists: PathExists) -> Result<i64> {
        let mut gone = Vec::new();
        for entry in ["b.bin", "nested", "nested/a.txt"] {
            if !exists(&join(&[path, entry])).await {
                gone.push(entry);
            }
        }
        self.0.borrow_mut().push(format!("applyPartialDelete {path} gone={}", gone.join(",")));
        Ok(if gone.is_empty() { 0 } else { 4 })
    }
    async fn apply_rename(&self, from: &str, to: &str) -> Result<()> {
        self.0.borrow_mut().push(format!("applyRename {from} {to}"));
        Ok(())
    }
}

struct Harness {
    root: String,
    appdir: String,
    workspaces: String,
    app: Fastify,
    /// Every dependency call, in order.
    calls: Calls,
    /// Whether each close_tree_users call saw its tree still on disk.
    closed_while_existing: Rc<RefCell<Vec<bool>>>,
    _dir: TempDir,
}

type RemoveAsRoot = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<RootRemoval>>>;

fn harness_with(supported: bool, remove_as_root: Option<RemoveAsRoot>) -> Harness {
    let dir = temp_dir("orq-storage-routes-");
    let root = realpath(&dir).unwrap();
    let appdir = join(&[&root, "var/lib/orquester"]);
    let workspaces = join(&[&appdir, "workspaces"]);
    for made in [
        join(&[&workspaces, "acme/game/build"]),
        join(&[&appdir, ".ssh"]),
        join(&[&appdir, "daemon"]),
        join(&[&root, "data/foo/nested"]),
    ] {
        mkdir(&made, MkdirOptions::RECURSIVE).unwrap();
    }
    write_file(&join(&[&appdir, ".ssh/id_ed25519"]), "KEY").unwrap();
    write_file(&join(&[&root, "data/foo/nested/a.txt"]), "alpha").unwrap();
    write_file(&join(&[&root, "data/foo/b.bin"]), [0, 1, 2, 250]).unwrap();
    let mounts = [root.clone(), join(&[&root, "data"])].map(|path| MountPoint { path, read_only: false }).to_vec();
    let guard = create_storage_guard(StorageGuardConfig {
        root_dir: root.clone(),
        mount_points: Rc::new(move || mounts.clone()),
        appdir: appdir.clone(),
        home_dir: appdir.clone(),
        workspaces_dir: Rc::new({
            let workspaces = workspaces.clone();
            move || workspaces.clone()
        }),
        fs_root: Rc::new({
            let workspaces = workspaces.clone();
            move || workspaces.clone()
        }),
        daemon_checkout_dir: join(&[&root, "opt/orquester"]),
        tool_dirs: Vec::new(),
        secret_paths: None,
    });
    let calls = Calls::default();
    let closed_while_existing = Rc::<RefCell<Vec<bool>>>::default();
    let (closing, closed, notified, removing) = (calls.clone(), closed_while_existing.clone(), calls.clone(), calls.clone());
    let app = Fastify::default();
    register_storage_action_routes(
        &app,
        StorageActionRouteDeps {
            guard,
            supported,
            tree: Rc::new(FakeTree(calls.clone())),
            close_tree_users: Rc::new(move |canonical_path, raw_path| {
                closing.borrow_mut().push(format!("closeTreeUsers {canonical_path} {raw_path}"));
                closed.borrow_mut().push(exists(canonical_path));
                Box::pin(async { Ok(()) })
            }),
            notify_workspaces_changed: Rc::new(move |dir| {
                notified.borrow_mut().push(format!("notify {dir}"));
                Box::pin(async { Ok(()) })
            }),
            remove_as_root: Some(remove_as_root.unwrap_or_else(|| {
                Rc::new(move |path| {
                    removing.borrow_mut().push(format!("removeAsRoot {path}"));
                    Box::pin(async { Ok(RootRemoval::Unavailable) })
                })
            })),
        },
    );
    Harness { root, appdir, workspaces, app, calls, closed_while_existing, _dir: dir }
}
fn harness() -> Harness {
    harness_with(true, None)
}
impl Harness {
    fn p(&self, relative: &str) -> String {
        join(&[&self.root, relative])
    }
    async fn inject(&self, request: Inject) -> InjectResponse {
        self.app.inject(request).await.unwrap()
    }
    async fn del(&self, payload: Value) -> InjectResponse {
        self.inject(Inject::post(storage_routes::DELETE).payload(payload)).await
    }
    async fn ren(&self, path: &str, new_name: &str) -> InjectResponse {
        self.inject(Inject::post(storage_routes::RENAME).payload(json!({ "path": path, "newName": new_name }))).await
    }
    async fn download(&self, path: &str) -> InjectResponse {
        self.inject(Inject::get(storage_routes::DOWNLOAD).query("path", path)).await
    }
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}
fn code(response: &InjectResponse) -> String {
    response.json().unwrap()["code"].as_str().unwrap_or_default().to_owned()
}

/// delete outside the workspaces root needs the typed name, then frees the scanned size
#[rt::test]
async fn delete_outside_the_workspaces_root_needs_the_typed_name() {
    let h = harness();
    let target = h.p("data/foo");

    let mismatch = h.del(json!({ "path": target, "confirm": "fo" })).await;
    assert_eq!((mismatch.status_code, &*code(&mismatch)), (400, "STORAGE_CONFIRM_MISMATCH"));
    assert_eq!(code(&h.del(json!({ "path": target })).await), "STORAGE_CONFIRM_MISMATCH");
    assert!(exists(&target));
    assert!(h.calls().is_empty());

    let ok = h.del(json!({ "path": target, "confirm": "foo" })).await;
    assert_eq!(ok.status_code, 200);
    assert_eq!(ok.json().unwrap(), json!({ "ok": true, "freedBytes": 4096 }));
    assert!(!exists(&target));
    // A project symlinked out here roots its sessions here: they are closed first. No workspace notice.
    assert_eq!(h.calls(), [format!("sizeOf {target}"), format!("closeTreeUsers {target} {target}"), format!("applyDelete {target}")]);
    assert_eq!(*h.closed_while_existing.borrow(), [true]);
}

/// a delete that stops partway keeps the saved scan in step with what it removed and says why
#[rt::test]
async fn a_delete_that_stops_partway_says_why() {
    let h = harness();
    let target = h.p("data/foo");
    // The service user can't remove entries of a read-only folder, as with a root-owned one.
    chmod(&join(&[&target, "nested"]), 0o555).unwrap();
    let res = h.del(json!({ "path": target, "confirm": "foo" })).await;
    chmod(&join(&[&target, "nested"]), 0o755).unwrap();
    assert_eq!((res.status_code, &*code(&res)), (400, "STORAGE_ERROR"));
    let message = res.json().unwrap()["message"].as_str().unwrap().to_owned();
    let why = rt::re!(r"^Deleted 4 B, then stopped: permission denied removing .*nested\/a\.txt\.");
    assert!(why.test(&message), "{message}");
    assert!(!exists(&join(&[&target, "b.bin"])));
    assert!(exists(&join(&[&target, "nested/a.txt"])));
    assert_eq!(
        h.calls(),
        [
            format!("sizeOf {target}"),
            format!("closeTreeUsers {target} {target}"),
            format!("removeAsRoot {target}"),
            format!("applyPartialDelete {target} gone=b.bin")
        ]
    );
}

/// a delete the service user lacks permission for is finished as root where the host allows it
#[rt::test]
async fn a_delete_without_permission_is_finished_as_root() {
    // Stands in for `sudo rm -rf`: root is not stopped by the folder's mode.
    let remove: RemoveAsRoot = Rc::new(|path| {
        let path = path.to_owned();
        Box::pin(async move {
            fs::chmod(&join(&[&path, "nested"]), 0o755).await?;
            fs::rm(&path, RmOptions::RECURSIVE).await?;
            Ok(RootRemoval::Removed)
        })
    });
    let h = harness_with(true, Some(remove));
    let target = h.p("data/foo");
    chmod(&join(&[&target, "nested"]), 0o555).unwrap();

    let res = h.del(json!({ "path": target, "confirm": "foo" })).await;
    assert_eq!(res.status_code, 200);
    assert_eq!(res.json().unwrap(), json!({ "ok": true, "freedBytes": 4096 }));
    assert!(!exists(&target));
    assert_eq!(h.calls(), [format!("sizeOf {target}"), format!("closeTreeUsers {target} {target}"), format!("applyDelete {target}")]);
}

/// delete inside the workspaces root closes what is rooted there first, then notifies
#[rt::test]
async fn delete_inside_the_workspaces_root_closes_then_notifies() {
    let h = harness();
    let target = join(&[&h.workspaces, "acme/game"]);
    // Addressed through a symlink outside the workspaces root: judged (and closed) at its real place.
    symlink(&join(&[&h.workspaces, "acme"]), &h.p("data/acme-link")).unwrap();
    let raw = h.p("data/acme-link/game");

    let res = h.del(json!({ "path": raw })).await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert!(!exists(&target));
    assert_eq!(
        h.calls(),
        [
            format!("sizeOf {target}"),
            format!("closeTreeUsers {target} {raw}"),
            format!("notify {}", join(&[&h.workspaces, "acme"])),
            format!("applyDelete {target}")
        ]
    );
    assert_eq!(*h.closed_while_existing.borrow(), [true]);
}

/// delete refuses protected paths, also through a symlinked parent
#[rt::test]
async fn delete_refuses_protected_paths_also_through_a_symlinked_parent() {
    let h = harness();
    symlink(&h.appdir, &h.p("data/foo/home")).unwrap();
    for path in [join(&[&h.appdir, ".ssh"]), h.p("data/foo/home/.ssh"), h.workspaces.clone()] {
        let res = h.del(json!({ "path": path, "confirm": ".ssh" })).await;
        assert_eq!((res.status_code, &*code(&res)), (403, "STORAGE_FORBIDDEN"), "{path}");
        assert!(res.json().unwrap()["message"].as_str().is_some_and(|message| !message.is_empty()));
    }
    assert!(exists(&join(&[&h.appdir, ".ssh/id_ed25519"])));
    assert!(exists(&h.workspaces));
    assert!(h.calls().is_empty());

    assert_eq!(code(&h.del(json!({ "path": h.p("data/gone"), "confirm": "gone" })).await), "STORAGE_PATH_NOT_FOUND");
    assert_eq!(code(&h.del(json!({ "path": "data/foo" })).await), "INVALID_REQUEST");
}

/// rename takes a plain name, never overwrites, and keeps the saved scan in step
#[rt::test]
async fn rename_takes_a_plain_name_and_never_overwrites() {
    let h = harness();
    let source = h.p("data/foo/nested");

    for new_name in ["a/b", "..", "  ", "x\\y"] {
        let res = h.ren(&source, new_name).await;
        assert_eq!((res.status_code, &*code(&res)), (400, "INVALID_REQUEST"), "{new_name}");
    }
    let conflict = h.ren(&source, "b.bin").await;
    assert_eq!((conflict.status_code, &*code(&conflict)), (409, "STORAGE_EXISTS"));
    assert!(exists(&source));
    assert_eq!(read_file(&h.p("data/foo/b.bin")).unwrap().len(), 4);

    // rename(2) does nothing for two hard links of one file, so the other name is a conflict too.
    let linked = h.p("data/foo/linked.bin");
    link(&h.p("data/foo/b.bin"), &linked).unwrap();
    assert_eq!(code(&h.ren(&linked, "b.bin").await), "STORAGE_EXISTS");

    let ssh = join(&[&h.appdir, ".ssh"]);
    assert_eq!(h.ren(&ssh, "ssh-old").await.status_code, 403);
    assert!(exists(&ssh));
    assert!(h.calls().is_empty());

    let ok = h.ren(&source, " renamed ").await;
    let target = h.p("data/foo/renamed");
    assert_eq!(ok.json().unwrap(), json!({ "ok": true, "path": target }));
    assert_eq!(read_file_to_string(&join(&[&target, "a.txt"])).unwrap(), "alpha");
    assert_eq!(h.calls(), [format!("notify {}", h.p("data/foo")), format!("applyRename {source} {target}")]);
}

/// a rename that only changes the case goes through
#[rt::test]
async fn a_rename_that_only_changes_the_case_goes_through() {
    let h = harness();
    // A disk that folds case finds the file itself under the new name.
    let res = h.ren(&h.p("data/foo/b.bin"), "B.bin").await;
    assert_eq!(res.json().unwrap(), json!({ "ok": true, "path": h.p("data/foo/B.bin") }));
    let names = readdir(&h.p("data/foo")).unwrap();
    assert!(names.iter().any(|name| name == "B.bin") && !names.iter().any(|name| name == "b.bin"), "{names:?}");
}

/// download streams a file, zips a folder, and refuses secrets
#[rt::test]
async fn download_streams_a_file_zips_a_folder_and_refuses_secrets() {
    let h = harness();
    let file = h.download(&h.p("data/foo/b.bin")).await;
    assert_eq!(file.status_code, 200);
    assert_eq!(file.raw_payload[..], [0, 1, 2, 250]);
    assert!(file.header("content-disposition").unwrap().contains("filename=\"b.bin\""));

    let key = join(&[&h.appdir, ".ssh/id_ed25519"]);
    for path in [&key, &h.appdir] {
        let res = h.download(path).await;
        assert_eq!((res.status_code, &*code(&res)), (403, "STORAGE_FORBIDDEN"), "{path}");
    }
    // A link to a secret is judged by its target.
    symlink(&key, &h.p("data/foo/key")).unwrap();
    let via_link = h.download(&h.p("data/foo/key")).await;
    assert_eq!(via_link.status_code, 403);
    assert!(!via_link.body().contains("KEY"));

    // A file in the home that was never on a credential list, renamed or not, stays in the home.
    let gnupg = join(&[&h.appdir, ".gnupg"]);
    mkdir(&gnupg, MkdirOptions::new()).unwrap();
    write_file(&join(&[&gnupg, "secring.gpg"]), "GPG").unwrap();
    assert_eq!(h.ren(&gnupg, "gnupg-old").await.status_code, 200);
    let renamed = h.download(&join(&[&h.appdir, "gnupg-old/secring.gpg"])).await;
    assert_eq!(renamed.status_code, 403);
    assert!(!renamed.body().contains("GPG"));

    // No zip tool on PATH: folder zip not exercised.
    if resolve_zip_tool().is_none() {
        return;
    }
    let folder = h.download(&h.p("data/foo/nested")).await;
    assert_eq!(folder.status_code, 200);
    assert_eq!(folder.header("content-type"), Some("application/zip"));
    // bsdtar pads stdout to a block boundary; the reader requires the ZIP end record at the end.
    let data = folder.raw_payload.clone();
    let end = rt::buffer::last_index_of(&data, b"PK\x05\x06");
    let zip = end.map_or(data.clone(), |end| data.slice(..end + 22 + usize::from(u16::from_le_bytes([data[end + 20], data[end + 21]]))));
    let mut archive = zip_js::from_buffer(zip, zip_js::Options::default()).await.unwrap();
    let mut names = Vec::new();
    while let Some(entry) = archive.read_entry().await.unwrap() {
        names.push(entry.file_name.clone());
    }
    assert!(names.iter().any(|name| name == "nested/a.txt"), "{names:?}");
}

/// a file download serves the byte range a media player asks for
#[rt::test]
async fn a_file_download_serves_the_byte_range_asked_for() {
    let h = harness();
    let ranged = async |range: &str| {
        h.inject(Inject::get(storage_routes::DOWNLOAD).query("path", h.p("data/foo/b.bin")).header("range", range)).await
    };

    let middle = ranged("bytes=1-2").await;
    assert_eq!((middle.status_code, middle.header("content-range")), (206, Some("bytes 1-2/4")));
    assert_eq!(middle.raw_payload[..], [1, 2]);

    let tail = ranged("bytes=-1").await;
    assert_eq!(tail.status_code, 206);
    assert_eq!(tail.raw_payload[..], [250]);

    let past = ranged("bytes=4-").await;
    assert_eq!((past.status_code, past.header("content-range")), (416, Some("bytes */4")));
}

/// a file download never sends more bytes than its stat size promised
#[rt::test]
async fn a_file_download_never_sends_more_bytes_than_its_stat_size() {
    let h = harness();
    // procfs files stat as size 0 but read non-empty: the extreme of a file that grew after its stat. (This harness's guard is rooted in a
    // temp dir, so its kernel-tree rule doesn't cover the real /proc.)
    let res = h.download("/proc/self/status").await;
    assert_eq!(res.status_code, 200, "{}", res.body());
    assert_eq!(res.header("content-length"), Some("0"));
    assert!(res.raw_payload.is_empty());
}

/// every action answers 501 off Linux
#[rt::test]
async fn every_action_answers_501_off_linux() {
    let h = harness_with(false, None);
    let target = h.p("data/foo");
    let responses =
        [h.del(json!({ "path": target, "confirm": "foo" })).await, h.ren(&target, "bar").await, h.download(&target).await];
    for res in responses {
        assert_eq!((res.status_code, &*code(&res)), (501, "STORAGE_UNSUPPORTED"));
    }
    assert!(exists(&target));
}
