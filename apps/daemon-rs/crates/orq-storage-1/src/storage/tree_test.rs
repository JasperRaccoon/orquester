//! Port of apps/daemon/src/storage/tree.test.ts
use super::*;
use orq_api_5::api_pkg::{StorageErrorCode, StorageNodeActions, StorageNodeProject, StorageScanTrigger};

fn allowed() -> StorageNodeActions {
    StorageNodeActions { confirm_delete: true, ..StorageNodeActions::default() }
}

struct Guard {
    actions: fn(&str) -> StorageNodeActions,
    project: fn(&str) -> Option<StorageNodeProject>,
}
impl StorageGuardPort for Guard {
    fn actions_for(&self, path: &str, _kind: StorageNodeKind) -> StorageNodeActions {
        (self.actions)(path)
    }
    fn project_for(&self, path: &str) -> Option<StorageNodeProject> {
        (self.project)(path)
    }
}
fn app_project() -> StorageNodeProject {
    StorageNodeProject { workspace: "demo".to_owned(), project: "app".to_owned(), project_path: "/srv/ws/demo/app".to_owned() }
}
fn guard() -> Rc<dyn StorageGuardPort> {
    Rc::new(Guard {
        actions: |path| match path {
            "/" | "/var" => StorageNodeActions { delete: Some("protected".to_owned()), rename: Some("protected".to_owned()), ..allowed() },
            _ => allowed(),
        },
        project: |path| path.starts_with("/srv/ws/demo/app").then(app_project),
    })
}
fn query(path: Option<&str>, depth: Option<i64>, guard: Rc<dyn StorageGuardPort>) -> SubtreeQuery {
    SubtreeQuery { path: path.map(str::to_owned), depth, guard }
}

fn file(name: &str, size: i64) -> ScanNode {
    ScanNode { name: name.to_owned(), size, apparent: size, items: 1, ..ScanNode::default() }
}
fn dir_with(name: &str, mut children: Vec<ScanNode>, smaller: Option<SmallerEntries>) -> ScanNode {
    children.sort_by_key(|child| std::cmp::Reverse(child.size));
    let folded = smaller.unwrap_or_default();
    ScanNode {
        name: name.to_owned(),
        dir: true,
        size: children.iter().map(|child| child.size).sum::<i64>() + folded.size,
        apparent: children.iter().map(|child| child.apparent).sum::<i64>() + folded.apparent,
        items: children.iter().map(|child| child.items).sum::<i64>() + 1 + folded.items,
        unreadable: false,
        children: Some(children.into_iter().map(ScanNodeRef::new).collect()),
        smaller,
    }
}
fn dir(name: &str, children: Vec<ScanNode>) -> ScanNode {
    dir_with(name, children, None)
}

fn summary(scanned: i64, used: Option<i64>) -> StorageScanSummary {
    StorageScanSummary {
        started_at: "2026-11-13T03:00:00.000Z".to_owned(),
        finished_at: "2026-11-13T03:04:00.000Z".to_owned(),
        duration_ms: 240_000,
        trigger: StorageScanTrigger::Schedule,
        scanner_version: "v5.39.0".to_owned(),
        scanned_bytes: scanned,
        apparent_bytes: scanned,
        items: 0,
        unreadable_dirs: 1,
        used_bytes_at_scan: used,
        unaccounted_bytes: used.map_or(0, |used| (used - scanned).max(0)),
    }
}
fn scan_of(volume: &str, root: ScanNode, unaccounted: Option<i64>) -> SavedScan {
    let summary = summary(root.size, unaccounted.map(|unaccounted| root.size + unaccounted));
    SavedScan { volume: volume.to_owned(), summary, root: root.into() }
}

fn root_scan() -> SavedScan {
    let app = dir("app", vec![file("model.bin", 400_000_000), dir("node_modules", vec![file("x", 50_000_000)])]);
    let locked = ScanNode { unreadable: true, ..dir("locked", vec![]) };
    let root = dir(
        "/",
        vec![
            dir("var", vec![dir("lib", vec![dir("big", vec![file("blob", 2_000_000_000)]), locked])]),
            dir("srv", vec![dir("ws", vec![dir("demo", vec![app])])]),
            file("swapfile", 1_000_000_000),
        ],
    );
    scan_of("/", root, Some(500_000_000))
}

fn children(node: &StorageNode) -> &[StorageNode] {
    node.children.as_deref().unwrap()
}

/// the volume root answers depth levels of children, biggest first, with the unaccounted block and annotations
#[test]
fn the_volume_root_answers_depth_levels_of_children() {
    let response = subtree(&root_scan(), &query(None, None, guard())).unwrap();
    let root = &response.root;
    assert_eq!((&*root.path, &*root.name), ("/", "/"));
    assert_eq!(response.ancestors, []);
    // The root adds up to the disk's used space.
    assert_eq!(root.size_bytes, 3_450_000_000 + 500_000_000);
    let names: Vec<_> = children(root).iter().map(|child| &*child.name).collect();
    assert_eq!(names, ["var", "swapfile", "Unaccounted (not readable)", "srv"]);
    let unaccounted = &children(root)[2];
    assert_eq!(
        (unaccounted.kind, &*unaccounted.path, unaccounted.size_bytes, &unaccounted.actions),
        (StorageNodeKind::Unaccounted, "/", 500_000_000, &None)
    );
    assert_eq!(root.actions.as_ref().unwrap().delete.as_deref(), Some("protected"));
    // Default depth 3: /var/lib/big is listed but its children are not.
    let lib = &children(&children(root)[0])[0];
    let big = &children(lib)[0];
    assert_eq!(big.path, "/var/lib/big");
    assert_eq!(big.children, None);
    assert!(big.has_children);
    // Too small to draw, but folding a lone entry would only rename it.
    let locked = children(lib).iter().find(|child| child.name == "locked").unwrap();
    assert_eq!((locked.unreadable, locked.has_children), (Some(true), false));
}

/// a subtree has a breadcrumb, no unaccounted block, project annotations and no double slashes
#[test]
fn a_subtree_has_a_breadcrumb_and_project_annotations() {
    let response = subtree(&root_scan(), &query(Some("/srv/ws/demo/app"), Some(1), guard())).unwrap();
    let ancestors: Vec<_> = response.ancestors.iter().map(|ancestor| (&*ancestor.name, &*ancestor.path)).collect();
    assert_eq!(ancestors, [("/", "/"), ("srv", "/srv"), ("ws", "/srv/ws"), ("demo", "/srv/ws/demo")]);
    let root = &response.root;
    assert_eq!(root.size_bytes, 450_000_000);
    let listed: Vec<_> = children(root).iter().map(|child| (&*child.path, child.kind, child.children.is_none())).collect();
    assert_eq!(
        listed,
        [("/srv/ws/demo/app/model.bin", StorageNodeKind::File, true), ("/srv/ws/demo/app/node_modules", StorageNodeKind::Dir, true)]
    );
    assert_eq!(children(root)[1].project, Some(app_project()));
    assert_eq!(root.project.as_ref().unwrap().workspace, "demo");
}

/// depth is clamped to 1…6 and a path outside the saved scan is not found
#[test]
fn depth_is_clamped_and_a_path_outside_the_scan_is_not_found() {
    let node = (1..=9).rev().fold(file("leaf", 10), |node, level| dir(&format!("d{level}"), vec![node]));
    let scan = scan_of("/data", dir("/data", vec![node]), None);
    let levels = |depth| {
        let mut current = subtree(&scan, &query(None, Some(depth), guard())).unwrap().root;
        let mut count = 0;
        while let Some(first) = current.children.take().and_then(|children| children.into_iter().next()) {
            current = first;
            count += 1;
        }
        count
    };
    assert_eq!([levels(0), levels(2), levels(99)], [1, 2, 6]);
    assert_eq!(children(&subtree(&scan, &query(None, None, guard())).unwrap().root)[0].path, "/data/d1");
    for path in ["/data/nope", "/datastore", "/data/d1/../d1"] {
        let error = subtree(&scan, &query(Some(path), None, guard())).unwrap_err();
        assert_eq!(error.code(), Some(StorageErrorCode::StoragePathNotFound.as_str()), "{path}");
    }
}

/// children too small to draw, or beyond 150, fold into one other node; a dir's smaller entries are a child
#[test]
fn children_too_small_or_beyond_150_fold_into_one_other_node() {
    let mut many: Vec<ScanNode> = (0..300).map(|index| file(&format!("f{index}"), 100_000_000 + index)).collect();
    many.extend([file("huge", 10_000_000_000), file("tiny", 1)]);
    let crowded = dir_with("crowded", many, Some(SmallerEntries { size: 2_000_000_000, apparent: 2_000_000_000, items: 4000 }));
    let scan = scan_of("/", dir("/", vec![crowded]), None);
    let response = subtree(&scan, &query(Some("/crowded"), Some(1), guard())).unwrap();
    let children = children(&response.root);
    assert_eq!(children.len(), 151);
    let first: Vec<_> = children[..2].iter().map(|c| (&*c.name, c.kind, &*c.path, c.items, c.actions.clone())).collect();
    assert_eq!(
        first,
        [
            ("huge", StorageNodeKind::File, "/crowded/huge", 1, Some(allowed())),
            ("4,000 smaller entries", StorageNodeKind::Smaller, "/crowded", 4000, None)
        ]
    );
    let (other, shown) = children.split_last().unwrap();
    assert_eq!((other.kind, &*other.path), (StorageNodeKind::Other, "/crowded"));
    // 300 + huge + tiny + smaller = 303 entries; 150 shown.
    assert_eq!((&*other.name, other.items), ("153 other entries", 153));
    assert_eq!(shown.iter().map(|child| child.size_bytes).sum::<i64>() + other.size_bytes, response.root.size_bytes);
    assert!(shown.is_sorted_by(|a, b| a.size_bytes >= b.size_bytes));
}

/// Open in Files: a project dir and what is inside it carry the project; a loose file in a workspace does not
#[test]
fn a_loose_file_in_a_workspace_does_not_carry_a_project() {
    // As the real guard: path logic only, so <workspaces>/<workspace>/README.md reads as a project.
    let path_guard = Rc::new(Guard {
        actions: |_| allowed(),
        project: |path| {
            let mut segments = path.strip_prefix("/srv/ws/")?.split('/');
            let (workspace, project) = (segments.next().filter(|s| !s.is_empty())?, segments.next().filter(|s| !s.is_empty())?);
            let project_path = format!("/srv/ws/{workspace}/{project}");
            Some(StorageNodeProject { workspace: workspace.to_owned(), project: project.to_owned(), project_path })
        },
    });
    let demo = dir("demo", vec![dir("app", vec![file("model.bin", 400_000_000)]), file("README.md", 300_000_000)]);
    let scan = scan_of("/", dir("/", vec![dir("srv", vec![dir("ws", vec![demo])])]), None);
    let root = subtree(&scan, &query(Some("/srv/ws/demo"), Some(2), path_guard)).unwrap().root;
    let listed: Vec<_> = children(&root).iter().map(|child| (&*child.path, child.project.clone())).collect();
    assert_eq!(listed, [("/srv/ws/demo/app", Some(app_project())), ("/srv/ws/demo/README.md", None)]);
    assert_eq!(children(&children(&root)[0])[0].project, Some(app_project()));
}

/// Huge sparse files fold into `other` without an overflow, and an entry can still be dropped after.
#[test]
fn entries_past_the_largest_integer_fold_and_are_removed() {
    let sparse = |name: &str| ScanNode { apparent: i64::MAX, ..file(name, 1) };
    let mut root = dir("/", vec![file("big", 1_000_000)]);
    root.children.as_mut().unwrap().extend([sparse("a").into(), sparse("b").into()]);
    (root.size, root.apparent, root.items) = (1_000_002, i64::MAX, 4);
    let mut scan = scan_of("/", root, None);
    let response = subtree(&scan, &query(None, None, guard())).unwrap();
    let other = &children(&response.root)[1];
    assert_eq!((other.kind, other.size_bytes, other.apparent_bytes), (StorageNodeKind::Other, 2, i64::MAX));
    assert!(remove_from_scan(&mut scan, "/a"));
    assert_eq!((scan.summary.scanned_bytes, scan.summary.items), (1_000_001, 3));
}

/// A rename onto an entry drops the entry it replaced; one to another directory drops the node.
#[test]
fn a_rename_replaces_an_entry_and_a_move_drops_the_node() {
    let mut scan = scan_of("/", dir("/", vec![dir("d", vec![file("a", 5), file("b", 3)]), file("c", 1)]), Some(10));
    assert!(rename_in_scan(&mut scan, "/d/a", "/d/b"));
    let size_of = |scan: &SavedScan, path: &str| find_node(scan, path).map(|found| found.node.borrow().size);
    assert_eq!((size_of(&scan, "/d/a"), size_of(&scan, "/d/b"), size_of(&scan, "/d")), (None, Some(5), Some(5)));
    assert_eq!((scan.summary.scanned_bytes, scan.summary.used_bytes_at_scan), (6, Some(16)));
    assert!(rename_in_scan(&mut scan, "/d/b", "/b"));
    assert_eq!((size_of(&scan, "/b"), size_of(&scan, "/d")), (None, Some(0)));
    assert!(!rename_in_scan(&mut scan, "/d/b", "/d/x"));
    assert!(!remove_from_scan(&mut scan, "/"));
}
