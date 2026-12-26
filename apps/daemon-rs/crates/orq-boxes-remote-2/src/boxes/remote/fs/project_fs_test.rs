//! Port of apps/daemon/src/boxes/remote/fs/project-fs.test.ts
use crate::boxes::remote::fs::test_box::{BoxDiskConnection, BoxDiskOptions, FakeBoxRegistryOptions, box_disk_connection, fake_box_registry};
use orq_api_5::api_pkg::BoxPathMap;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxReadFileOptions, BoxRegistry};
use orq_boxes_remote_1::boxes::remote::fs::errors::{BoxFsUnavailableCode, BoxFsUnavailableError};
use orq_boxes_remote_1::boxes::remote::fs::paths::BoxPaths;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    BoxProjectFs, HostProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsLocation, ProjectFsWriteOptions, locate_project_fs,
};
use orq_config_3::config_pkg::fs::FsSandboxError;
use rt::fs::MkdirOptions;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use rt::{Error, Result};
use std::cell::RefCell;
use std::rc::Rc;

fn mkdirs(path: &str) {
    sync::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}

// the mapping layer

/// "Windows mapping: host → box → host round-trips, and outside paths answer null"
#[test]
fn windows_mapping_round_trips() {
    let paths = BoxPaths::new(BoxPathMap::WindowsPrefix { prefix: "C:\\orq".into() });
    for host in ["/var/lib/orquester/workspaces/acme/engine", "/var/lib/a b/ü.txt", "/"] {
        let at_box = paths.to_box(host).unwrap();
        assert!(at_box.starts_with("C:\\orq"), "{at_box}");
        assert_eq!(paths.to_host(&at_box).as_deref(), Some(host));
    }
    assert_eq!(paths.to_box("/var/lib/x/../y//z").unwrap(), "C:\\orq\\var\\lib\\y\\z", "normalized before mapping");
    assert_eq!(paths.to_host("c:/ORQ/var/lib/x").as_deref(), Some("/var/lib/x"), "case and separators as Windows reads them");
    assert_eq!(paths.to_host("C:\\orq\\var\\lib\\x\\..\\y").as_deref(), Some("/var/lib/y"));
    assert_eq!(paths.to_host("D:\\other\\x"), None);
    assert_eq!(paths.to_host("C:\\orquester\\x"), None, "a sibling of the prefix is outside it");
    assert!(paths.to_box("relative/path").is_err());
}

/// "Windows mapping: containment compares case-insensitively; POSIX does not"
#[test]
fn windows_containment_compares_case_insensitively() {
    let segments = |of: &[&str]| Some(of.iter().map(|segment| (*segment).to_owned()).collect::<Vec<_>>());
    let windows = BoxPaths::new(BoxPathMap::WindowsPrefix { prefix: "C:\\orq".into() });
    assert_eq!(windows.segments_inside("C:\\orq\\var\\Proj", "c:\\ORQ\\var\\proj\\src\\a.ts"), segments(&["src", "a.ts"]));
    assert_eq!(windows.segments_inside("C:\\orq\\var\\proj", "C:\\orq\\var\\proj"), segments(&[]));
    assert_eq!(windows.segments_inside("C:\\orq\\var\\proj", "C:\\orq\\var\\project2\\a"), None);
    assert_eq!(windows.segments_inside("C:\\orq\\var\\proj", "C:\\orq\\var"), None);

    let posix = BoxPaths::new(BoxPathMap::Identity);
    assert_eq!(posix.to_box("/a/b").unwrap(), "/a/b");
    assert_eq!(posix.to_host("/a/b").as_deref(), Some("/a/b"));
    assert_eq!(posix.to_host("relative"), None);
    assert_eq!(posix.segments_inside("/a/Proj", "/a/proj/x"), None);
    assert_eq!(posix.segments_inside("/a/proj", "/a/proj/x/y"), segments(&["x", "y"]));
}

// containment through the box

/// A box on a disk of its own, and its file system.
struct Box_ {
    _dir: TempDir,
    root: String,
    connection: Rc<BoxDiskConnection>,
    fs: BoxProjectFs,
}
fn disk_box(windows: bool) -> Box_ {
    let dir = temp_dir("orq-projectfs-");
    let root = sync::realpath(dir.path()).unwrap();
    let connection = box_disk_connection(BoxDiskOptions { disk: root.clone(), windows, ..Default::default() });
    Box_ { _dir: dir, root, fs: BoxProjectFs::new(connection.clone()), connection }
}
impl Box_ {
    /// Where the box's copy of a host path is on this machine.
    fn local(&self, host_path: &str) -> String {
        self.connection.local(&self.fs.to_box(host_path).unwrap())
    }
}
fn is_sandbox_error(result: Result<String>) -> bool {
    result.is_err_and(|error| error.is::<FsSandboxError>())
}

/// "assertInside realpaths in the box and answers host paths (POSIX and Windows boxes)"
#[rt::test]
async fn assert_inside_realpaths_in_the_box_and_answers_host_paths() {
    for windows in [false, true] {
        let b = disk_box(windows);
        let project = "/srv/ws/acme/engine";
        let at = |rest: &str| format!("{project}/{rest}");
        mkdirs(&b.local(&at("src")));
        sync::write_file(&b.local(&at("src/a.ts")), "a").unwrap();
        mkdirs(&b.local("/etc"));
        sync::symlink(&b.local("/etc"), &b.local(&at("etc-link"))).unwrap();
        sync::symlink(&b.local(&at("src")), &b.local(&at("src-link"))).unwrap();

        let inside = async |target: String| b.fs.assert_inside(project, &target).await;
        assert_eq!(inside(at("src/a.ts")).await.unwrap(), at("src/a.ts"));
        assert_eq!(inside(at("src/new/deeper.ts")).await.unwrap(), at("src/new/deeper.ts"), "missing tail kept");
        assert_eq!(inside(at("src-link/a.ts")).await.unwrap(), at("src/a.ts"), "an in-project link resolves");
        assert!(is_sandbox_error(inside(at("etc-link/passwd")).await));
        assert!(is_sandbox_error(inside(at("../other")).await));
        assert_eq!(b.fs.realpath(&at("src-link")).await.unwrap(), at("src"), "windows: {windows}");
    }
}

/// "assertInside answers the root's host spelling when the box's root realpaths elsewhere (macOS /var)"
#[rt::test]
async fn assert_inside_answers_the_roots_host_spelling() {
    let b = disk_box(false);
    // In the box `/var` is a link to `/private/var`, as on macOS.
    mkdirs(&b.connection.local("/private/var/ws/engine/src"));
    sync::symlink(&b.connection.local("/private/var"), &b.connection.local("/var")).unwrap();
    assert_eq!(b.fs.assert_inside("/var/ws/engine", "/var/ws/engine/src/x.ts").await.unwrap(), "/var/ws/engine/src/x.ts");
}

fn window(offset: Option<i64>, length: i64) -> ProjectFsBoundedReadOptions {
    ProjectFsBoundedReadOptions { offset, ..ProjectFsBoundedReadOptions::new(length) }
}

/// "HostProjectFs and BoxProjectFs answer the same for the same files"
#[rt::test]
async fn host_and_box_answer_the_same_for_the_same_files() {
    let b = disk_box(false);
    let (at_box, host) = (&b.fs, HostProjectFs);
    // The box disk's `/p` is the host's `<root>/p`: compare each answer, mapped.
    let on_host = |rest: &str| format!("{}/p{rest}", b.root);
    mkdirs(&on_host("/d"));
    sync::write_file(&on_host("/f.txt"), "hello").unwrap();
    assert_eq!(at_box.stat("/p/f.txt", Default::default()).await.unwrap(), host.stat(&on_host("/f.txt"), Default::default()).await.unwrap());
    let (mut in_box, mut in_host) = (at_box.readdir("/p").await.unwrap(), host.readdir(&on_host("")).await.unwrap());
    in_box.sort_by(|a, b| a.name.cmp(&b.name));
    in_host.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(in_box, in_host);
    assert_eq!(at_box.read("/p/f.txt", window(Some(1), 3)).await.unwrap(), "ell");
    assert_eq!(host.read(&on_host("/f.txt"), window(Some(1), 3)).await.unwrap(), "ell");
    assert_eq!(at_box.stat("/p/missing", Default::default()).await.unwrap(), None);
    assert_eq!(host.stat(&on_host("/missing"), Default::default()).await.unwrap(), None);
    let mkdirs = ProjectFsWriteOptions { mkdirs: true, ..Default::default() };
    at_box.write_file("/p/new/w.txt", "box".into(), mkdirs.clone()).await.unwrap();
    host.write_file(&on_host("/new/h.txt"), "host".into(), mkdirs).await.unwrap();
    assert_eq!(host.read(&on_host("/new/w.txt"), window(None, 64)).await.unwrap(), "box");
    assert_eq!(at_box.read("/p/new/h.txt", window(None, 64)).await.unwrap(), "host");
}

/// "read always asks the box for its length, refuses a missing one, and fails when the box sends more" (a missing, infinite or
/// fractional length cannot be written here)
#[rt::test]
async fn read_always_asks_the_box_for_its_length() {
    let b = disk_box(false);
    let host_file = format!("{}/p/f.txt", b.root);
    mkdirs(&format!("{}/p", b.root));
    sync::write_file(&host_file, "0123456789").unwrap();
    let asked: Rc<RefCell<Vec<Option<i64>>>> = Rc::default();
    let (record, inner) = (asked.clone(), b.connection.read_file.borrow().clone());
    let below = inner.clone();
    b.connection.read_file.replace(Rc::new(move |path, options| {
        record.borrow_mut().push(options.length);
        below(path, options)
    }));

    assert_eq!(b.fs.read("/p/f.txt", window(None, 4)).await.unwrap(), "0123");
    assert_eq!(b.fs.read("/p/f.txt", window(None, 100)).await.unwrap(), "0123456789", "fewer at the end of the file");
    assert_eq!(*asked.borrow(), [Some(4), Some(100)]);
    assert_eq!(b.fs.read("/p/f.txt", window(None, -1)).await.unwrap_err().name(), "RangeError");
    assert_eq!(HostProjectFs.read(&host_file, window(None, -1)).await.unwrap_err().name(), "RangeError");
    assert_eq!(asked.borrow().len(), 2, "no read went to the box without a length");

    // A box that ignores the range it was asked for: the read fails instead of growing the buffer.
    b.connection.read_file.replace(Rc::new(move |path, _| inner(path, BoxReadFileOptions::default())));
    let error = b.fs.read("/p/f.txt", window(None, 4)).await.unwrap_err();
    assert!(error.message().contains("more than the 4 bytes"), "{error}");
}

// selection

fn unavailable(error: &Error) -> (i64, BoxFsUnavailableCode) {
    let error = error.downcast_ref::<BoxFsUnavailableError>().unwrap();
    (error.status(), error.code)
}

/// "locateProjectFs: host without a registry or outside box projects; 409/410 for unusable boxes"
#[rt::test]
async fn locate_project_fs_finds_the_box_of_a_path() {
    let b = disk_box(false);
    let connection: Rc<dyn BoxConnection> = b.connection.clone();
    let registry = fake_box_registry(FakeBoxRegistryOptions { project_path: "/ws/acme/engine".into(), connection: Some(connection), ..Default::default() });
    let locate = |path: &str| locate_project_fs(Some(&*registry as &dyn BoxRegistry), path);
    let is_host = |located: Result<ProjectFsLocation>| matches!(located, Ok(ProjectFsLocation::Host));
    assert!(is_host(locate_project_fs(None, "/ws/acme/engine/x")));
    assert!(is_host(locate("/ws/acme/other/x")));
    assert!(is_host(locate("/ws/acme/engine/../other")), "resolved before locating");
    let ProjectFsLocation::Box { project_root, .. } = locate("/ws/acme/engine/src").unwrap() else { panic!("on the host") };
    assert_eq!(project_root, "/ws/acme/engine");

    let refused = |path: &str| unavailable(&locate(path).err().unwrap());
    b.connection.set_connected(false);
    assert_eq!(refused("/ws/acme/engine"), (409, BoxFsUnavailableCode::BoxNotReady));
    b.connection.set_connected(true);
    registry.record.borrow_mut().state = "provisioning".into();
    assert!(matches!(locate("/ws/acme/engine"), Ok(ProjectFsLocation::Box { .. })), "a connected box being set up is usable");
    for state in ["destroyed", "destroying"] {
        registry.record.borrow_mut().state = state.into();
        assert_eq!(refused("/ws/acme/engine"), (410, BoxFsUnavailableCode::BoxDestroyed));
    }
    let never_connected = fake_box_registry(FakeBoxRegistryOptions { project_path: "/ws/acme/engine".into(), box_id: Some("b2".into()), ..Default::default() });
    assert_eq!(unavailable(&locate_project_fs(Some(&*never_connected), "/ws/acme/engine").err().unwrap()).0, 409);

    // A link that drops mid-call answers 409, not a file error.
    registry.record.borrow_mut().state = "ready".into();
    b.connection.set_connected(false);
    let error = b.fs.stat("/ws/acme/engine", Default::default()).await.unwrap_err();
    assert_eq!(unavailable(&error).1, BoxFsUnavailableCode::BoxNotReady);
}
