//! Port of apps/daemon/src/boxes/remote/fs/secret-files.test.ts
//!
//! The secret-files disk operations for a clone in a box: the host's safety rules, through the box link.
use crate::boxes::remote::fs::test_box::{BoxDiskConnection, BoxDiskOptions, FakeBoxRegistryOptions, box_disk_connection, fake_box_registry};
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use orq_boxes_remote_1::boxes::remote::fs::secret_files::{
    BoxAwareSecretFileIo, box_aware_secret_file_io, box_git_runner, read_box_clone_file, watch_box_dir, write_box_clone_file,
};
use orq_root_2::archive::on_path;
use orq_secret_files_1::secret_files::files::{CloneFileError, CloneFileRead, CloneFileRefusal, WriteCloneFileOptions, scan_candidates, tracked_paths};
use rt::abort::AbortController;
use rt::fs::MkdirOptions;
use rt::fs::sync;
use rt::process::{ExecFileOptions, exec_file};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const CLONE: &str = "/ws/acme/engine";

struct Fixture {
    _dir: TempDir,
    fs: BoxProjectFs,
    connection: Rc<BoxDiskConnection>,
    root: String,
}
fn setup() -> Fixture {
    setup_with(vec!["/ws".into()])
}
fn setup_with(arg_roots: Vec<String>) -> Fixture {
    let dir = temp_dir("orq-box-secrets-");
    // `link` names the temp file and the target by their box paths.
    let options = BoxDiskOptions { disk: sync::realpath(dir.path()).unwrap(), arg_roots, ..Default::default() };
    let connection = box_disk_connection(options);
    let fs = BoxProjectFs::new(connection.clone());
    let root = connection.local(&fs.to_box(CLONE).unwrap());
    mkdirs(&root);
    Fixture { _dir: dir, fs, connection, root }
}
fn mkdirs(path: &str) {
    sync::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}
impl Fixture {
    fn local(&self, rel: &str) -> String {
        format!("{}/{rel}", self.root)
    }
    fn write_local(&self, rel: &str, text: &str) {
        sync::write_file(&self.local(rel), text).unwrap();
    }
    fn read_local(&self, rel: &str) -> String {
        sync::read_file_to_string(&self.local(rel)).unwrap()
    }
    async fn read(&self, rel: &str) -> CloneFileRead {
        read_box_clone_file(&self.fs, CLONE, rel).await.unwrap()
    }
    async fn write(&self, rel: &str, content: &str, mode: Option<u32>, options: WriteCloneFileOptions) -> Result<(), CloneFileError> {
        write_box_clone_file(&self.fs, CLONE, rel, content.as_bytes(), mode, options).await.map_err(|error| error.downcast_ref::<CloneFileError>().unwrap().clone())
    }
    fn io(&self) -> BoxAwareSecretFileIo {
        let connection = self.connection.clone();
        let registry: Rc<dyn BoxRegistry> =
            fake_box_registry(FakeBoxRegistryOptions { project_path: CLONE.into(), connection: Some(connection), ..Default::default() });
        box_aware_secret_file_io(Rc::new(move || Some(registry.clone())))
    }
}
fn refused(refusal: CloneFileRefusal) -> CloneFileRead {
    CloneFileRead::Refused { refusal }
}
fn text_of(read: CloneFileRead) -> (String, u32) {
    let CloneFileRead::File { content, mode, .. } = read else { panic!("{read:?}") };
    (String::from_utf8(content).unwrap(), mode)
}
fn create_only() -> WriteCloneFileOptions {
    WriteCloneFileOptions { create_only: true, ..Default::default() }
}
fn contained_in(dir: &str) -> WriteCloneFileOptions {
    WriteCloneFileOptions { contained_in: Some(dir.into()), ..Default::default() }
}

/// "readBoxCloneFile reads a regular file and refuses links, nested repos and outsiders"
#[rt::test]
async fn read_box_clone_file_reads_a_regular_file_and_refuses_the_rest() {
    let f = setup();
    mkdirs(&f.local("config"));
    f.write_local("config/.env", "TOKEN=abc\n");
    sync::chmod(&f.local("config/.env"), 0o640).unwrap();
    assert_eq!(text_of(f.read("config/.env").await), ("TOKEN=abc\n".into(), 0o640));

    assert_eq!(f.read("config/.env.local").await, CloneFileRead::Missing { parent_exists: true });
    assert_eq!(f.read("nope/.env").await, CloneFileRead::Missing { parent_exists: false });

    let etc = f.connection.local("/etc");
    mkdirs(&etc);
    sync::write_file(&format!("{etc}/.env"), "BOX=secret\n").unwrap();
    sync::symlink(&format!("{etc}/.env"), &f.local(".env")).unwrap();
    assert_eq!(f.read(".env").await, refused(CloneFileRefusal::Symlink));
    sync::symlink(&etc, &f.local("linked")).unwrap();
    assert_eq!(f.read("linked/.env").await, refused(CloneFileRefusal::Symlink));
    mkdirs(&f.local("vendor/sub/.git"));
    f.write_local("vendor/sub/.env", "X=1\n");
    assert_eq!(f.read("vendor/sub/.env").await, refused(CloneFileRefusal::Outside));
    mkdirs(&f.local("dir.env"));
    assert_eq!(f.read("dir.env").await, refused(CloneFileRefusal::NotAFile));

    f.connection.set_connected(false);
    let read = f.io().files.read_clone_file(CLONE, "config/.env").await.unwrap();
    assert_eq!(read, refused(CloneFileRefusal::Unreadable), "an unreachable box reads as unreadable");
}

/// "writeBoxCloneFile writes atomically with the mode, never creates folders, and createOnly never replaces"
#[rt::test]
async fn write_box_clone_file_writes_atomically_with_the_mode() {
    let f = setup();
    f.write(".env", "A=1\n", Some(0o640), Default::default()).await.unwrap();
    assert_eq!(f.read_local(".env"), "A=1\n");
    assert_eq!(sync::lstat(&f.local(".env")).unwrap().mode & 0o777, 0o640);
    f.write(".env", "A=2\n", None, Default::default()).await.unwrap();
    assert_eq!(f.read_local(".env"), "A=2\n");

    assert!(f.write(".env", "A=3\n", None, create_only()).await.unwrap_err().exists);
    assert_eq!(f.read_local(".env"), "A=2\n");
    f.write(".env.local", "B=1\n", None, create_only()).await.unwrap();
    assert_eq!(f.read_local(".env.local"), "B=1\n");

    assert!(f.write("missing/.env", "x", None, Default::default()).await.unwrap_err().parent_missing);
    assert_eq!(f.write(".env", "x", None, contained_in("/elsewhere")).await.unwrap_err().refusal, Some(CloneFileRefusal::Outside));
    f.write(".env", "A=4\n", None, contained_in("/ws")).await.unwrap();
    assert_eq!(f.read_local(".env"), "A=4\n");
    assert!(sync::readdir(&f.root).unwrap().iter().all(|name| !name.contains("orq-tmp")), "no temp left");
}

/// "without hard links, createOnly never replaces a file that appeared meanwhile"
#[rt::test]
async fn without_hard_links_create_only_never_replaces_a_file_that_appeared_meanwhile() {
    // No argument is mapped into the box's disk, so `link` fails.
    let f = setup_with(vec![]);
    let (below, rival) = (f.connection.request.borrow().clone(), f.local(".env"));
    f.connection.request.replace(Rc::new(move |method, params, options| {
        if method == "fs.rename" {
            sync::write_file(&rival, "RIVAL=1\n").unwrap();
        }
        below(method, params, options)
    }));
    assert!(f.write(".env", "A=1\n", None, create_only()).await.unwrap_err().exists);
    assert_eq!(f.read_local(".env"), "RIVAL=1\n");
    assert_eq!(sync::readdir(&f.root).unwrap(), [".env"], "no temp left");
}

/// "createOnly never writes into a directory that appeared at the target meanwhile"
#[rt::test]
async fn create_only_never_writes_into_a_directory_that_appeared_at_the_target_meanwhile() {
    for linked in [true, false] {
        let f = setup();
        let (below, target, folder) = (f.connection.request.borrow().clone(), f.local(".env"), f.connection.local("/etc"));
        mkdirs(&folder);
        f.connection.request.replace(Rc::new(move |method, params, options| {
            match method.as_str() {
                "fs.chmod" if linked => sync::symlink(&folder, &target).unwrap(),
                "fs.chmod" => mkdirs(&target),
                _ => {}
            }
            below(method, params, options)
        }));
        assert!(f.write(".env", "A=1\n", None, create_only()).await.unwrap_err().exists);
        assert!(sync::readdir(&f.local(".env")).unwrap().is_empty(), "no copy of the secret in the directory");
        assert_eq!(sync::readdir(&f.root).unwrap(), [".env"], "no temp left");
    }
}

/// "writeBoxCloneFile refuses a symlink at the target and never writes through it"
#[rt::test]
async fn write_box_clone_file_refuses_a_symlink_at_the_target() {
    let f = setup();
    mkdirs(&f.connection.local("/etc"));
    let target = f.connection.local("/etc/target");
    sync::write_file(&target, "untouched").unwrap();
    sync::symlink(&target, &f.local(".env")).unwrap();
    assert_eq!(f.write(".env", "x", None, Default::default()).await.unwrap_err().refusal, Some(CloneFileRefusal::Symlink));
    assert_eq!(sync::read_file_to_string(&target).unwrap(), "untouched");
}

/// "git runs in the box for the candidate scan and the tracked check"
#[rt::test]
async fn git_runs_in_the_box_for_the_scan_and_the_tracked_check() {
    if !on_path("git") {
        return;
    }
    let f = setup();
    f.write_local(".gitignore", ".env*\n!.env.example\n");
    f.write_local(".env", "A=1\n");
    f.write_local(".env.example", "A=\n");
    mkdirs(&f.local("apps/web"));
    f.write_local("apps/web/.env.local", "B=1\n");
    for args in [&["init", "-q"][..], &["add", ".gitignore", ".env.example"]] {
        exec_file("git", args, ExecFileOptions { cwd: Some(f.root.clone()), ..Default::default() }).await.unwrap();
    }
    let git = box_git_runner(&f.fs);
    assert_eq!(scan_candidates(CLONE, Some(git.clone()), None).await, [".env", "apps/web/.env.local"]);
    let tracked = tracked_paths(CLONE, &[".env".into(), ".env.example".into()], Some(git.clone()), None).await.unwrap();
    assert_eq!(tracked.into_iter().collect::<Vec<_>>(), [".env.example"]);
    assert!(f.connection.execs.borrow().iter().all(|exec| exec.command == "git" && exec.cwd.as_deref() == Some(CLONE)), "git ran in the box, in the clone");
    let aborted = AbortController::new();
    aborted.abort();
    assert!(git(CLONE.into(), vec!["status".into()], Some(aborted.signal())).await.is_err());
}

/// "watchBoxDir filters events, invalidates on a link drop, and unsubscribes on close"
#[rt::test]
async fn watch_box_dir_filters_events_and_invalidates_on_a_link_drop() {
    let f = setup();
    let changes: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let errors = Rc::new(Cell::new(0));
    let (changed, failed) = (changes.clone(), errors.clone());
    let config = format!("{CLONE}/config");
    let handle = watch_box_dir(
        &f.fs,
        &config,
        Rc::new(move |name| changed.borrow_mut().push(name.map(str::to_owned))),
        Rc::new(move |_| failed.set(failed.get() + 1)),
    )
    .unwrap();
    // The request leaves on the next turn.
    rt::promise::tick().await;
    let params = f.connection.calls.borrow().iter().find(|call| call.method == "fs.watch").expect("fs.watch was requested").params.clone();
    let watch_id = params["watchId"].clone();
    assert_eq!((&params["path"], &params["recursive"]), (&json!(config), &json!(false)));

    let change = |watch_id: serde_json::Value, changes: serde_json::Value| f.connection.emit_event("fs.change", &json!({ "watchId": watch_id, "changes": changes }));
    let env = json!({ "path": format!("{config}/.env"), "type": "update" });
    change(json!("someone-else"), json!([{ "path": format!("{config}/x"), "type": "update" }]));
    change(watch_id.clone(), json!([env, { "path": format!("{config}/.env.local"), "type": "create" }]));
    assert_eq!(*changes.borrow(), [Some(".env".into()), Some(".env.local".into())]);

    f.connection.set_connected(false);
    assert_eq!(changes.borrow()[2..], [None], "a link drop asks for a check");
    assert_eq!(errors.get(), 1, "and reports the watch dead (the check re-arms it)");
    // Closed while the link is down: the unwatch is asked all the same, so a connection that replays watches forgets this one.
    let asked: Rc<RefCell<Vec<_>>> = Rc::default();
    let out = asked.clone();
    f.connection.request.replace(Rc::new(move |method, params, _| {
        out.borrow_mut().push((method, params));
        Box::pin(async { Ok(json!(null)) })
    }));
    handle.close();
    change(watch_id.clone(), json!([env]));
    assert_eq!(changes.borrow().len(), 3, "nothing after close");
    rt::promise::tick().await;
    assert_eq!(*asked.borrow(), [("fs.unwatch".to_owned(), json!({ "watchId": watch_id }))]);
}

/// "boxAwareSecretFileIo routes host clones to the host helpers and box clones to the box"
#[rt::test]
async fn box_aware_secret_file_io_routes_by_clone() {
    let f = setup();
    let host = temp_dir("orq-host-clone-");
    let host_clone = sync::realpath(host.path()).unwrap();
    host.write(".env", "HOST=1\n");
    f.write_local(".env", "BOX=1\n");
    let io = f.io();
    assert_eq!(text_of(io.files.read_clone_file(&host_clone, ".env").await.unwrap()).0, "HOST=1\n");
    assert_eq!(text_of(io.files.read_clone_file(CLONE, ".env").await.unwrap()).0, "BOX=1\n");
    assert!((io.dir_identity)(CLONE.into()).await.is_some());
    assert_eq!((io.dir_identity)(format!("{CLONE}/missing")).await, None);
    let no_boxes = box_aware_secret_file_io(Rc::new(|| None));
    let read = no_boxes.files.read_clone_file(CLONE, ".env").await.unwrap();
    assert_eq!(read, CloneFileRead::Missing { parent_exists: false }, "plugin off: every path is a host path");
}
