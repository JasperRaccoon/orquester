use super::*;
use rt::fs::{MkdirOptions, RmOptions};
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};

fn scratch() -> TempDir {
    temp_dir("orquester-recent-projects-")
}
async fn dir(path: String) -> String {
    rt::fs::mkdir(&path, MkdirOptions::RECURSIVE).await.unwrap();
    path
}
/// A workspaces root that stays `root`.
fn at(root: &TempDir) -> Rc<dyn Fn() -> String> {
    let path = root.path().to_owned();
    Rc::new(move || path.clone())
}
fn quiet() -> Option<Rc<dyn Logger>> {
    Some(rt::console::silent())
}
fn service(root: &TempDir, logger: Option<Rc<dyn Logger>>) -> RecentProjectsService {
    RecentProjectsService::new(&root.join("recent-projects.json"), at(root), logger, None)
}
/// A service whose side-table is what `meta` holds.
fn with_meta(root: &TempDir, meta: &Rc<RefCell<WorkspacesConfig>>) -> RecentProjectsService {
    let meta = meta.clone();
    let read: ReadWorkspacesMeta = Rc::new(move || {
        let meta = meta.borrow().clone();
        Box::pin(async { Ok(meta) })
    });
    RecentProjectsService::new(&root.join("recent-projects.json"), at(root), None, Some(read))
}
fn meta(workspaces: Value) -> WorkspacesConfig {
    json::from_value(json!({ "version": 1, "workspaces": workspaces })).unwrap()
}
fn acme_hides_hidden() -> Value {
    json!({ "name": "acme", "createdAt": "2026-01-01T00:00:00.000Z", "isArchived": false, "archivedProjects": ["hidden"] })
}
fn record_changes(service: &RecentProjectsService) -> Rc<RefCell<Vec<Vec<RecentProjectSummary>>>> {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let seen = changes.clone();
    service.lifecycle.changed.on(move |list| seen.borrow_mut().push(list.clone()));
    changes
}
fn paths(list: &[RecentProjectSummary]) -> Vec<&str> {
    list.iter().map(|entry| entry.path.as_str()).collect()
}
fn archived(list: &[RecentProjectSummary], path: &str) -> Option<bool> {
    list.iter().find(|entry| entry.path == path).unwrap().is_archived
}

/// describeProjectPath accepts only `<workspacesDir>/<workspace>/<project>`
#[test]
fn describe_accepts_only_projects() {
    let site = Some(DescribedProject { name: "site".into(), workspace: "acme".into() });
    for path in ["/ws/acme/site", "/ws/acme/site/", "/ws/acme/x/../site"] {
        assert_eq!(describe_project_path("/ws", path), site, "{path}");
    }
    // A workspace dir, the root, too deep, outside the tree; and isValidName parity with the project routes: no dot-directories.
    for path in ["/ws/acme", "/ws", "/ws/acme/site/src", "/etc/passwd", "/ws/.hidden/site", "/ws/acme/.git"] {
        assert_eq!(describe_project_path("/ws", path), None, "{path}");
    }
}

/// markInteracted records only existing directories, one event each
#[rt::test]
async fn records_only_existing_directories() {
    let root = scratch();
    let service = service(&root, None);
    service.load().await;
    let changes = record_changes(&service);
    let real = dir(root.join("acme/site")).await;
    let file = root.write("acme/notes.md", "x");

    assert_eq!(service.mark_interacted(&root.join("acme/ghost")).await, None, "never existed");
    assert_eq!(service.mark_interacted(&file).await, None, "a file is not a project");
    assert_eq!(changes.borrow().len(), 0, "a rejected mark is not a mutation");

    assert!(service.mark_interacted(&real).await.is_some());
    assert_eq!(changes.borrow().len(), 1, "one event per accepted mark");
    // snapshot() is what POST returns: no liveness sweep, so no second event.
    assert_eq!(paths(&service.snapshot().await), [&real]);
    assert_eq!(changes.borrow().len(), 1);
}

/// (Rust only) a mark whose directory is pruned by a `list()` before it ends still answers its record
#[rt::test]
async fn a_mark_pruned_meanwhile_answers_its_record() {
    let root = scratch();
    let site = dir(root.join("acme/site")).await;
    // The first look at the side-table is the mark's own, after it wrote the list: the directory goes and another client lists.
    let marked: Rc<RefCell<std::rc::Weak<RecentProjectsService>>> = Rc::default();
    let (service, gone) = (marked.clone(), site.clone());
    let read: ReadWorkspacesMeta = Rc::new(move || {
        let (service, gone) = (service.take().upgrade(), gone.clone());
        Box::pin(async move {
            if let Some(service) = service {
                rt::fs::rm(&gone, RmOptions { recursive: true, ..RmOptions::FORCE }).await?;
                assert_eq!(service.list().await, []);
            }
            Ok(meta(json!([])))
        })
    });
    let service = Rc::new(RecentProjectsService::new(&root.join("recent-projects.json"), at(&root), None, Some(read)));
    *marked.borrow_mut() = Rc::downgrade(&service);

    let recorded = service.mark_interacted(&site).await.expect("the interaction was recorded");
    assert_eq!((recorded.path, recorded.interaction_count, recorded.is_archived), (site, 1, None));
    assert_eq!(service.snapshot().await, []);
}

/// markInteracted follows a workspaces directory moved while the daemon runs
#[rt::test]
async fn follows_a_moved_workspaces_directory() {
    let root = scratch();
    let workspaces_dir = Rc::new(RefCell::new(root.join("old")));
    let current = workspaces_dir.clone();
    let service = RecentProjectsService::new(&root.join("recent-projects.json"), Rc::new(move || current.borrow().clone()), None, None);
    service.load().await;
    let project = dir(root.join("new/acme/site")).await;

    *workspaces_dir.borrow_mut() = root.join("new");
    service.mark_interacted(&project).await;
    assert_eq!(paths(&service.list().await), [project]);
}

/// markInteracted upserts newest-first, counts, caps, and persists
#[rt::test]
async fn upserts_newest_first() {
    let root = scratch();
    let index_path = root.join("daemon/recent-projects.json");
    let service = RecentProjectsService::new(&index_path, at(&root), None, None);
    service.load().await;
    let mut projects = Vec::new();
    for i in 0..35 {
        let path = dir(root.join(&format!("acme/p{i:02}"))).await;
        service.mark_interacted(&path).await;
        projects.push(path);
    }

    let list = service.list().await;
    assert_eq!(list.len(), 30);
    assert_eq!(list[0].path, projects[34]);
    assert_eq!((list[0].name.as_str(), list[0].workspace.as_str(), list[0].interaction_count), ("p34", "acme", 1));
    assert!(!paths(&list).contains(&projects[0].as_str()), "the oldest marks fell off the cap");

    // Re-marking bumps the entry to the front and increments its count; a trailing slash is the same project, not a second entry.
    let revisited = &projects[5];
    service.mark_interacted(&format!("{revisited}/")).await;
    let list = service.list().await;
    assert_eq!((list.len(), &list[0].path, list[0].interaction_count), (30, revisited, 2));

    // Everything survives a reload from disk. Ordering after a reload comes from the (millisecond-resolution) timestamps, so compare
    // the set, not the order.
    let reloaded = RecentProjectsService::new(&index_path, at(&root), None, None);
    reloaded.load().await;
    let after = reloaded.list().await;
    let set = |list: &[RecentProjectSummary]| list.iter().map(|entry| entry.path.clone()).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(set(&after), set(&list));
    assert_eq!(after.iter().find(|entry| entry.path == *revisited).unwrap().interaction_count, 2);
}

/// list drops entries whose directory is gone, and persists the prune
#[rt::test]
async fn list_prunes_gone_directories() {
    let root = scratch();
    let service = service(&root, None);
    service.load().await;
    let kept = dir(root.join("acme/kept")).await;
    let gone = dir(root.join("acme/gone")).await;
    service.mark_interacted(&kept).await;
    service.mark_interacted(&gone).await;
    assert_eq!(service.list().await.len(), 2);

    let changes = record_changes(&service);
    rt::fs::rm(&gone, RmOptions { recursive: true, force: true, ..Default::default() }).await.unwrap();
    assert_eq!(paths(&service.list().await), [&kept]);
    assert_eq!(changes.borrow().len(), 1, "prune notifies once");
    // A second read has nothing left to prune, so it must not re-notify.
    service.list().await;
    assert_eq!(changes.borrow().len(), 1);

    let written = on_disk(&root).await;
    assert_eq!(written["projects"].as_array().unwrap().iter().map(|entry| &entry["path"]).collect::<Vec<_>>(), [&json!(kept)]);
}

/// two lists at once prune the gone project only, with one event
#[rt::test]
async fn two_lists_at_once_prune_the_gone_project_only() {
    let root = scratch();
    let service = service(&root, None);
    service.load().await;
    let (first, gone, last) = (root.join("acme/first"), root.join("acme/gone"), root.join("acme/last"));
    for path in [&first, &gone, &last] {
        service.mark_interacted(&dir(path.clone()).await).await;
    }
    let changes = record_changes(&service);
    rt::fs::rm(&gone, RmOptions { recursive: true, ..RmOptions::FORCE }).await.unwrap();

    for list in futures::future::join_all([service.list(), service.list()]).await {
        assert_eq!(paths(&list), [&last, &first]);
    }
    assert_eq!(changes.borrow().len(), 1);
}

/// list joins the workspaces side-table for the archive curtain
#[rt::test]
async fn list_joins_the_archive_curtain() {
    let root = scratch();
    let (plain, hidden, in_archived) = (root.join("acme/plain"), root.join("acme/hidden"), root.join("old/site"));
    let old = json!({ "name": "old", "createdAt": "2026-01-01T00:00:00.000Z", "isArchived": true, "archivedProjects": [] });
    let table = Rc::new(RefCell::new(meta(json!([acme_hides_hidden(), old]))));
    let service = with_meta(&root, &table);
    service.load().await;
    for path in [&plain, &hidden, &in_archived] {
        service.mark_interacted(&dir(path.clone()).await).await;
    }

    let list = service.list().await;
    assert_eq!(archived(&list, &plain), None, "a visible project carries no flag");
    assert_eq!(archived(&list, &hidden), Some(true), "listed in the workspace's archivedProjects");
    assert_eq!(archived(&list, &in_archived), Some(true), "the whole workspace is archived");
    // snapshot() (what POST returns) re-reads the side-table itself.
    assert_eq!(archived(&service.snapshot().await, &hidden), Some(true));

    // Un-archiving is picked up on the next list().
    table.replace(meta(json!([])));
    assert!(service.list().await.iter().all(|entry| entry.is_archived.is_none()));
}

/// markInteracted and snapshot re-read the curtain, not the set list() left behind
#[rt::test]
async fn mark_and_snapshot_re_read_the_curtain() {
    let root = scratch();
    let hidden = dir(root.join("acme/hidden")).await;
    let other = dir(root.join("acme/other")).await;
    let table = Rc::new(RefCell::new(meta(json!([]))));
    let service = with_meta(&root, &table);
    service.load().await;
    service.mark_interacted(&hidden).await;
    let changes = record_changes(&service);

    // Archived AFTER the only list()/mark that read the side-table.
    table.replace(meta(json!([acme_hides_hidden()])));
    service.mark_interacted(&other).await;
    assert_eq!(archived(&changes.borrow()[0], &hidden), Some(true), "the broadcast list carries the fresh curtain");
    table.replace(meta(json!([])));
    assert_eq!(archived(&service.snapshot().await, &hidden), None, "the POST response also carries a curtain changed since the broadcast");
}

/// an unreadable side-table keeps the previous curtain rather than un-hiding
#[rt::test]
async fn an_unreadable_side_table_keeps_the_curtain() {
    let root = scratch();
    let hidden = dir(root.join("acme/hidden")).await;
    let fail = Rc::new(Cell::new(false));
    let failing = fail.clone();
    let read: ReadWorkspacesMeta = Rc::new(move || {
        let failing = failing.get();
        Box::pin(async move { if failing { Err(rt::Error::new("workspaces.json is unreadable")) } else { Ok(meta(json!([acme_hides_hidden()]))) } })
    });
    let service = RecentProjectsService::new(&root.join("recent-projects.json"), at(&root), quiet(), Some(read));
    service.load().await;
    service.mark_interacted(&hidden).await;
    assert_eq!(service.list().await[0].is_archived, Some(true));
    fail.set(true);
    assert_eq!(service.list().await[0].is_archived, Some(true));
}

async fn on_disk(root: &TempDir) -> Value {
    json::parse(&rt::fs::read_file_to_string(&root.join("recent-projects.json")).await.unwrap()).unwrap()
}

/// a file that does not parse is kept aside, not written over
#[rt::test]
async fn an_unparsable_file_is_kept_aside() {
    let root = scratch();
    let project = dir(root.join("acme/site")).await;
    for content in ["{ not json", r#"{"version":2,"projects":[]}"#] {
        root.write("recent-projects.json", content);
        let service = service(&root, quiet());
        service.load().await;
        assert_eq!(service.list().await, []);
        service.mark_interacted(&project).await;
        assert_eq!(on_disk(&root).await["projects"][0]["path"], project);
        let names = rt::fs::readdir(root.path()).await.unwrap();
        let asides: Vec<&String> = names.iter().filter(|name| name.starts_with("recent-projects.json.corrupt-")).collect();
        assert_eq!(asides.len(), 1, "{names:?}");
        let aside = root.join(asides[0]);
        assert_eq!(rt::fs::read_file_to_string(&aside).await.unwrap(), content);
        rt::fs::rm(&aside, RmOptions::default()).await.unwrap();
    }
}

/// a file that cannot be read is not written over, and its entries join the list once it can
#[rt::test]
async fn an_unreadable_file_joins_the_list_later() {
    let root = scratch();
    let index_path = dir(root.join("recent-projects.json")).await; // reading a directory fails
    let (stored, marked) = (dir(root.join("acme/stored")).await, dir(root.join("acme/marked")).await);
    let service = service(&root, quiet());
    service.load().await;
    service.mark_interacted(&marked).await;
    assert_eq!(paths(&service.list().await), [&marked]);

    rt::fs::rm(&index_path, RmOptions { recursive: true, ..Default::default() }).await.unwrap();
    let entry = |path: &str| json!({ "name": "x", "workspace": "acme", "path": path, "lastInteractedAt": "2026-01-01T00:00:00.000Z", "interactionCount": 3 });
    root.write("recent-projects.json", json!({ "version": 1, "projects": [entry(&stored), entry(&marked)] }).to_string());
    service.mark_interacted(&marked).await;
    let written = on_disk(&root).await;
    let counts: Vec<_> = written["projects"].as_array().unwrap().iter().map(|entry| (&entry["path"], &entry["interactionCount"])).collect();
    assert_eq!(counts, [(&json!(marked), &json!(5)), (&json!(stored), &json!(3))]);
    assert_eq!(paths(&service.list().await), [&marked, &stored]);
}

/// load drops only the bad entries
#[rt::test]
async fn load_drops_only_the_bad_entries() {
    let root = scratch();
    let good = dir(root.join("acme/good")).await;
    let content = json!({ "version": 1, "projects": [
        { "name": "good", "workspace": "acme", "path": good, "lastInteractedAt": "2026-01-01T00:00:00.000Z" },
        { "name": "", "workspace": "acme", "path": "/nope", "lastInteractedAt": "2026-01-02T00:00:00.000Z" },
        "garbage"
    ] });
    root.write("recent-projects.json", content.to_string());
    let partial = service(&root, quiet());
    partial.load().await;
    let list = partial.list().await;
    assert_eq!(paths(&list), [&good]);
    // interactionCount defaults for a record written before the field existed.
    assert_eq!(list[0].interaction_count, 1);
}
