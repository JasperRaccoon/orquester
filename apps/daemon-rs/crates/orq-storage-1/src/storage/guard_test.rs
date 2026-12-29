//! Port of apps/daemon/src/storage/guard.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};

/// A miniature host: `root` plays "/", the appdir is the service user's home (as on a deployed host), `/data` is a second volume.
struct Host {
    root: String,
    appdir: String,
    workspaces: String,
    guard: Rc<dyn StorageGuard>,
    _dir: TempDir,
}
impl Host {
    fn p(&self, relative: &str) -> String {
        join(&[&self.root, relative])
    }
    fn app(&self, relative: &str) -> String {
        join(&[&self.appdir, relative])
    }
    fn workspace(&self, relative: &str) -> String {
        join(&[&self.workspaces, relative])
    }
}

fn host() -> Host {
    let dir = temp_dir("orq-storage-guard-");
    let root = fs::sync::realpath(&dir).unwrap();
    let p = |relative: &str| join(&[&root, relative]);
    let appdir = p("var/lib/orquester");
    let workspaces = join(&[&appdir, "workspaces"]);
    for made in [
        "var/lib/orquester/workspaces/acme/game/src",
        "var/lib/orquester/daemon/agent-accounts/claude/a1/home",
        "var/lib/orquester/.ssh",
        "var/lib/orquester/.claude",
        "var/lib/orquester/.cache/pip",
        "var/lib/orquester/.npm/_cacache",
        "var/lib/orquester/go/pkg/mod",
        "var/lib/orquester/bin",
        "var/lib/orquester2/junk",
        "opt/orquester/apps",
        "opt/orquester-tools/gdu/v5",
        "etc/orquester",
        "data/foo",
        "srv/ro/rw",
        "proc/self",
        "usr/share",
    ] {
        fs::sync::mkdir(&p(made), fs::MkdirOptions::RECURSIVE).unwrap();
    }
    for (file, text) in [
        ("var/lib/orquester/.ssh/id_ed25519", "KEY"),
        ("var/lib/orquester/.claude.json", "{}"),
        ("var/lib/orquester/.claude.json.bak-1", "{}"),
        ("var/lib/orquester/daemon/agent-accounts/claude/a1/home/.credentials.json", "{}"),
        ("var/lib/orquester/workspaces/acme/game/src/main.ts", "x"),
        ("proc/self/environ", "ORQUESTER_HTTP_PASSWORD=x"),
    ] {
        fs::sync::write_file(&p(file), text).unwrap();
    }
    let mount = |path: String, read_only: bool| MountPoint { path, read_only };
    let mounts = vec![
        mount(root.clone(), false),
        mount(p("data"), false),
        mount(p("var/lib/docker/overlay/abc/merged"), false),
        // read-only in the daemon's namespace, with a writable mount nested inside
        mount(p("srv/ro"), true),
        mount(p("srv/ro/rw"), false),
    ];
    let guard = create_storage_guard(StorageGuardConfig {
        root_dir: root.clone(),
        mount_points: Rc::new(move || mounts.clone()),
        appdir: appdir.clone(),
        home_dir: appdir.clone(),
        workspaces_dir: at(&workspaces),
        fs_root: at(&workspaces),
        daemon_checkout_dir: p("opt/orquester"),
        tool_dirs: vec![p("opt/orquester-tools/gdu")],
        secret_paths: Some(vec![p("etc/orquester")]),
    });
    Host { root, appdir, workspaces, guard, _dir: dir }
}

/// A root that stays `path`.
fn at(path: &str) -> Rc<dyn Fn() -> String> {
    let path = path.to_owned();
    Rc::new(move || path.clone())
}

fn actions(guard: &Rc<dyn StorageGuard>, path: &str) -> StorageNodeActions {
    guard.actions_for(path)
}
/// The status and code of a refusal.
fn refusal(check: &StorageGuardCheck) -> Option<(u16, StorageErrorCode)> {
    match check {
        StorageGuardCheck::Refused { status, code, .. } => Some((*status, *code)),
        StorageGuardCheck::Allowed { .. } => None,
    }
}

/// delete and rename refuse the system skeleton, mount points and Orquester's own state, with a reason
#[test]
fn delete_and_rename_refuse_the_system_skeleton_with_a_reason() {
    let h = host();
    for path in [
        h.root.clone(),                          // the root
        h.p("usr"),                              // a direct child of the root
        h.p("data"),                             // a volume root (mount point)
        h.p("var/lib/docker/overlay/abc/merged"), // a nested mount point
        h.p("var/lib/docker"),                   // an ancestor of a mount point
        h.app("daemon"),
        h.app("daemon/agent-accounts/claude"), // inside the daemon state
        h.app("app/remotes.json"),             // inside the client state
        h.p("opt/orquester/apps"),             // inside the running checkout
        h.workspaces.clone(),                  // the workspaces root (and fsRoot) itself
        h.p("opt/orquester-tools/gdu/v5"),     // inside a tool dir
        h.app(".ssh/id_ed25519"),              // inside a protected home entry
        h.app(".claude.json"),
        h.app("bin"),
        h.app("tmp"), // protected whether or not it exists yet
        h.p("etc/orquester"),
        h.appdir.clone(), // ancestors of protected entries
        h.p("var/lib"),
        h.p("proc/self/environ"), // a kernel pseudo-filesystem
        h.p("srv/ro/x"),          // on a read-only mount
    ] {
        let actions = actions(&h.guard, &path);
        assert!(actions.delete.is_some_and(|reason| !reason.is_empty()), "delete {path} has a reason");
        assert!(actions.rename.is_some(), "rename {path}");
    }
}

/// caches, project contents, top-level folders of a data volume and look-alike names stay actionable
#[test]
fn caches_project_contents_and_look_alike_names_stay_actionable() {
    let h = host();
    for path in [
        h.app(".cache"),
        h.app(".npm/_cacache"),
        h.app("go/pkg/mod"),
        h.p("data/foo"),
        h.workspace("acme"),
        h.workspace("acme/game/src/main.ts"),
        // segment-aware prefixes: none of these is inside (or an ancestor of) a protected path
        h.p("var/lib/orquester2/junk"),
        h.app("daemon2"),
        h.app(".sshx"),
        h.p("opt/orquester-tools/gdux"),
        // contents of protected parents' siblings, and of a direct child of the root
        h.p("usr/share"),
        // the nearest mount decides: a writable mount inside a read-only one
        h.p("srv/ro/rw/x"),
    ] {
        let actions = actions(&h.guard, &path);
        assert_eq!((actions.delete, actions.rename), (None, None), "{path}");
    }
}

/// download refuses the kernel trees and the home outside the workspaces, and any folder whose zip would contain them
#[test]
fn download_refuses_the_kernel_trees_and_the_home_outside_the_workspaces() {
    let h = host();
    for path in [
        h.app("daemon/agent-accounts/claude/a1/home/.credentials.json"),
        h.app(".ssh/id_ed25519"),
        h.app(".claude.json.bak-1"),
        h.app("app/remotes.json"),
        // no credential list can be complete: everything else in the home is refused too
        h.app(".local/share/opencode/auth.json"),
        h.app(".cache"),
        h.app("prod.env"),
        h.p("etc/orquester"),
        h.appdir.clone(),
        h.p("proc/self/environ"),
        h.p("proc"),
    ] {
        assert!(h.guard.actions_for(&path).download.is_some(), "download {path}");
    }
    for path in [h.p("var/lib"), h.p("etc"), h.root.clone()] {
        assert!(actions(&h.guard, &path).download.unwrap().contains("contains"), "download {path}");
    }
    for path in [h.workspaces.clone(), h.workspace("acme/game"), h.p("usr"), h.p("data")] {
        assert_eq!(actions(&h.guard, &path).download, None, "download {path}");
    }

    // A file browser rooted at the home opens it to download, but never the daemon's state.
    let wide = create_storage_guard(StorageGuardConfig {
        root_dir: h.root.clone(),
        mount_points: Rc::new(Vec::new),
        appdir: h.appdir.clone(),
        home_dir: h.appdir.clone(),
        workspaces_dir: at(&h.workspaces),
        fs_root: at(&h.appdir),
        daemon_checkout_dir: h.p("opt/orquester"),
        tool_dirs: Vec::new(),
        secret_paths: None,
    });
    assert_eq!(actions(&wide, &h.app(".cache")).download, None);
    assert!(actions(&wide, &h.app("daemon/agent-accounts")).download.is_some());
}

/// on the real root, /proc/self/environ (the daemon's env) is refused for every action
#[rt::test]
async fn on_the_real_root_the_daemons_env_is_refused_for_every_action() {
    let h = host();
    let guard = create_storage_guard(StorageGuardConfig {
        root_dir: "/".to_owned(),
        mount_points: Rc::new(|| vec![MountPoint { path: "/".to_owned(), read_only: false }]),
        appdir: h.appdir.clone(),
        home_dir: h.appdir.clone(),
        workspaces_dir: at(&h.workspaces),
        fs_root: at(&h.workspaces),
        daemon_checkout_dir: h.p("opt/orquester"),
        tool_dirs: Vec::new(),
        secret_paths: None,
    });
    for action in [StorageAction::Download, StorageAction::Delete, StorageAction::Rename] {
        let result = guard.check(action, "/proc/self/environ").await.unwrap();
        assert_eq!(refusal(&result), Some((403, StorageErrorCode::StorageForbidden)), "{action:?}");
    }
}

/// only deletes outside the workspaces root need the typed name
#[test]
fn only_deletes_outside_the_workspaces_root_need_the_typed_name() {
    let h = host();
    assert!(!actions(&h.guard, &h.workspace("acme/game")).confirm_delete);
    assert!(actions(&h.guard, &h.p("data/foo")).confirm_delete);
    assert!(actions(&h.guard, &h.app(".cache")).confirm_delete);
}

/// the guard follows roots moved while the daemon runs
#[test]
fn the_guard_follows_roots_moved_while_the_daemon_runs() {
    let h = host();
    let root = Rc::new(RefCell::new(h.workspaces.clone()));
    let current = root.clone();
    let live: Rc<dyn Fn() -> String> = Rc::new(move || current.borrow().clone());
    let guard = create_storage_guard(StorageGuardConfig {
        root_dir: h.root.clone(),
        mount_points: Rc::new(Vec::new),
        appdir: h.appdir.clone(),
        home_dir: h.appdir.clone(),
        workspaces_dir: live.clone(),
        fs_root: live,
        daemon_checkout_dir: h.p("opt/orquester"),
        tool_dirs: Vec::new(),
        secret_paths: None,
    });
    let moved = h.p("data/foo");
    assert_eq!(actions(&guard, &moved).delete, None);
    *root.borrow_mut() = moved.clone();
    assert!(actions(&guard, &moved).delete.unwrap().contains("the workspaces root"));
    assert!(!actions(&guard, &format!("{moved}/acme")).confirm_delete);
}

/// projectFor names the project a path is in
#[test]
fn project_for_names_the_project_a_path_is_in() {
    let h = host();
    let project =
        StorageNodeProject { workspace: "acme".to_owned(), project: "game".to_owned(), project_path: h.workspace("acme/game") };
    assert_eq!(h.guard.project_for(&h.workspace("acme/game/src/main.ts")), Some(project.clone()));
    assert_eq!(h.guard.project_for(&h.workspace("acme/game")), Some(project));
    assert_eq!(h.guard.project_for(&h.workspace("acme")), None);
    assert_eq!(h.guard.project_for(&format!("{}2/acme/game", h.workspaces)), None);
    assert_eq!(h.guard.project_for(&h.p("data/foo")), None);
}

/// check judges a path through a symlinked parent where it really is
#[rt::test]
async fn check_judges_a_path_through_a_symlinked_parent_where_it_really_is() {
    let h = host();
    let link = h.p("data/foo/link");
    fs::symlink(&h.app("daemon"), &link).await.unwrap();
    fs::symlink(&h.app(".ssh/id_ed25519"), &h.p("data/foo/key")).await.unwrap();
    let forbidden = Some((403, StorageErrorCode::StorageForbidden));

    let through = h.guard.check(StorageAction::Delete, &format!("{link}/agent-accounts")).await.unwrap();
    assert_eq!(refusal(&through), forbidden);
    // `..` is resolved before the symlink is judged too.
    let dotdot = h.guard.check(StorageAction::Rename, &format!("{}/data/foo/../foo/link/agent-accounts", h.root)).await.unwrap();
    assert_eq!(refusal(&dotdot), forbidden);

    // The link itself is an entry of /data/foo: deleting it only removes the link.
    let itself = h.guard.check(StorageAction::Delete, &link).await.unwrap();
    let StorageGuardCheck::Allowed { path, stats, .. } = itself else { panic!("refused") };
    assert_eq!(path, link);
    assert!(stats.is_symbolic_link());

    // Downloading reads through the link, so the target is what is judged.
    let key = h.guard.check(StorageAction::Download, &h.p("data/foo/key")).await.unwrap();
    assert_eq!(refusal(&key), forbidden);
    let via_parent = h.guard.check(StorageAction::Download, &format!("{link}/agent-accounts")).await.unwrap();
    assert_eq!(refusal(&via_parent), forbidden);
}

/// check answers not found for a missing path
#[rt::test]
async fn check_answers_not_found_for_a_missing_path() {
    let h = host();
    for action in [StorageAction::Delete, StorageAction::Rename, StorageAction::Download] {
        let result = h.guard.check(action, &h.p("data/nope/x")).await.unwrap();
        assert_eq!(refusal(&result), Some((404, StorageErrorCode::StoragePathNotFound)), "{action:?}");
    }
}

/// readMountPoints lists every mount point once with its read-only flag, decoding escaped characters
#[test]
fn read_mount_points_lists_every_mount_point_once() {
    let dir = temp_dir("orq-mountinfo-");
    let file = dir.write(
        "mountinfo",
        r"22 1 9:2 / / rw,relatime shared:1 - ext4 /dev/md2 rw
30 22 9:2 /etc /etc rw,relatime shared:1 - ext4 /dev/md2 rw
31 22 9:3 / /data rw,relatime shared:2 - ext4 /dev/md3 rw
32 31 9:3 /x /mnt/my\040disk rw - ext4 /dev/md3 rw
33 22 9:2 /etc /etc ro,relatime shared:1 - ext4 /dev/md2 rw
",
    );
    // /etc is mounted twice: the later (topmost) mount, read-only, is what applies.
    let points: Vec<_> = read_mount_points(Some(&file)).into_iter().map(|point| (point.path, point.read_only)).collect();
    let expected = [("/", false), ("/etc", true), ("/data", false), ("/mnt/my disk", false)];
    assert_eq!(points, expected.map(|(path, read_only)| (path.to_owned(), read_only)));
    assert_eq!(read_mount_points(Some(&dir.join("missing"))), []);
}
