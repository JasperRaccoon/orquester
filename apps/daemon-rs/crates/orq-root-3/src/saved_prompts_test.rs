use super::*;
use crate::broadcaster::{Broadcaster, sink};
use crate::git::git_test::run;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{AgentPrincipal, Workflow};
use orq_config_3::config_pkg::parse_workflows_file;
use orq_workflows_1::workflows::reference_index::ReferenceIndexSource;
use rt::fs::{MkdirOptions, RmOptions, chmod, mkdir, read_file_to_string, readdir, stat, symlink};
use rt::json::to_value;
use rt::promise::{Deferred, all};
use rt::testing::{TempDir, temp_dir};
use rt::time::{advance, mock_now};
use serde_json::json;
use std::collections::BTreeSet;

const USER: CallerPrincipal = CallerPrincipal::User;
const EXTERNAL: CallerPrincipal = CallerPrincipal::External { credential_id: None };
const RECURSIVE: RmOptions = RmOptions { recursive: true, force: true, max_retries: 0, retry_delay: 100 };

struct Scratch {
    root: TempDir,
    workspaces_dir: String,
    file: String,
}
impl Scratch {
    fn new() -> Self {
        let root = temp_dir("orquester-saved-prompts-");
        rt::fs::sync::mkdir(&root.join("workspaces"), MkdirOptions::RECURSIVE).unwrap();
        Self { workspaces_dir: root.join("workspaces"), file: root.join("daemon/saved-prompts.json"), root }
    }
    fn at(&self, path: &str) -> String {
        join(&[&self.workspaces_dir, path])
    }
    /// A fresh service over the same file: a daemon restart. Not loaded.
    fn service(&self) -> Rc<SavedPromptsService> {
        self.service_with(None)
    }
    fn service_with(&self, git: Option<Rc<dyn GitOriginReader>>) -> Rc<SavedPromptsService> {
        let (dir, root) = (self.workspaces_dir.clone(), self.workspaces_dir.clone());
        SavedPromptsService::new(SavedPromptsServiceOptions {
            file: self.file.clone(),
            workspaces_dir: Rc::new(move || dir.clone()),
            fs_root: Rc::new(move || root.clone()),
            git,
            logger: Some(rt::console::silent()),
        })
    }
    async fn restarted(&self) -> Rc<SavedPromptsService> {
        let service = self.service();
        service.load().await;
        service
    }
    /// A loaded service over an EMPTY library: past its first run, so nothing is seeded.
    async fn empty(&self) -> Rc<SavedPromptsService> {
        self.write(json!({ "version": 1, "prompts": [] }));
        self.restarted().await
    }
    /// The same, whose git finds no repository anywhere (a paused test must not wait on a real git, whose timeouts would fire).
    async fn without_git(&self) -> Rc<SavedPromptsService> {
        self.write(json!({ "version": 1, "prompts": [] }));
        let service = self.service_with(Some(Rc::new(FakeGit::new(|_| None))));
        service.load().await;
        service
    }
    /// `mkdir -p <workspaces>/<path>`; answers the path as the client spells it.
    async fn project(&self, path: &str) -> String {
        let path = self.at(path);
        mkdir(&path, MkdirOptions::RECURSIVE).await.unwrap();
        path
    }
    /// Writes `saved-prompts.json` by hand (a file some earlier run left).
    fn write(&self, content: Value) {
        self.root.write("daemon/saved-prompts.json", content.to_string());
    }
    async fn text(&self) -> String {
        read_file_to_string(&self.file).await.unwrap()
    }
    async fn on_disk(&self) -> Value {
        json::parse(&self.text().await).unwrap()
    }
    async fn stored_ids(&self) -> Vec<Value> {
        self.on_disk().await["prompts"].as_array().unwrap().iter().map(|prompt| prompt["id"].clone()).collect()
    }
    /// The names beside the library.
    async fn names(&self) -> Vec<String> {
        readdir(&self.root.join("daemon")).await.unwrap()
    }
}

type RemoteOf = Rc<dyn Fn(&str) -> Option<String>>;
/// Every directory is a repository's top level; `remote` names its origin.
struct FakeGit(RemoteOf);
impl FakeGit {
    fn new(remote: impl Fn(&str) -> Option<String> + 'static) -> Self {
        Self(Rc::new(remote))
    }
}
#[async_trait::async_trait(?Send)]
impl GitOriginReader for FakeGit {
    async fn remote_url(&self, cwd: &str) -> Result<Option<String>> {
        Ok((self.0)(cwd))
    }
    async fn top_level(&self, cwd: &str) -> Result<Option<String>> {
        Ok(Some(cwd.to_owned()))
    }
}

async fn repository(path: &str, remote: &str) {
    run(path, &["init", "-q", path]).await;
    run(path, &["-C", path, "remote", "add", "origin", remote]).await;
}

/// The service with the defaults of its TS signature.
trait Defaults {
    async fn add(&self, request: Value) -> Result<SavedPrompt>;
    async fn edit(&self, id: &str, patch: Value) -> Result<SavedPrompt>;
    async fn remove(&self, id: &str) -> Result<()>;
    async fn prompts(&self, project: Option<&str>) -> Vec<SavedPrompt>;
}
impl Defaults for Rc<SavedPromptsService> {
    async fn add(&self, request: Value) -> Result<SavedPrompt> {
        self.create(&request, &USER).await
    }
    async fn edit(&self, id: &str, patch: Value) -> Result<SavedPrompt> {
        self.update(id, &patch, &USER, WriteOptions::default()).await
    }
    async fn remove(&self, id: &str) -> Result<()> {
        self.delete(id, WriteOptions::default()).await
    }
    async fn prompts(&self, project: Option<&str>) -> Vec<SavedPrompt> {
        self.list(project, SavedPromptListOptions::default()).await.unwrap().prompts
    }
}
fn ids(prompts: &[SavedPrompt]) -> Vec<&str> {
    prompts.iter().map(|prompt| prompt.id.as_str()).collect()
}
fn repo_key(prompt: &SavedPrompt) -> Option<&str> {
    prompt.repo_key.as_ref().and_then(Option::as_deref)
}
/// A create request in `project`.
fn request(title: &str, project: Option<&str>) -> Value {
    json!({ "title": title, "body": "B", "projectPath": project })
}

/// Every event, as `{ type, … }`.
fn record_events(service: &SavedPromptsService) -> Rc<RefCell<Vec<Value>>> {
    let events = Rc::new(RefCell::new(Vec::new()));
    let log = events.clone();
    service.lifecycle.upserted.on(move |prompt| log.borrow_mut().push(json!({ "type": "upserted", "prompt": to_value(prompt) })));
    let log = events.clone();
    service.lifecycle.deleted.on(move |payload| log.borrow_mut().push(json!({ "type": "deleted", "id": payload.id, "projectPath": payload.project_path })));
    events
}
fn deleted(id: &str, project_path: Option<&str>) -> Value {
    json!({ "type": "deleted", "id": id, "projectPath": project_path })
}

#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, status: i64, code: &str) {
    let error = result.unwrap_err();
    let refusal = error.downcast_ref::<SavedPromptError>().unwrap_or_else(|| panic!("expected a SavedPromptError, got {error}"));
    assert_eq!((refusal.status, refusal.code.as_str()), (status, code), "{}", refusal.message);
}

/// A valid on-disk record, as a build of this feature writes it.
fn stored_record(overrides: Value) -> Value {
    let mut record = json!({
        "id": "p-1", "title": "Stored", "description": "", "body": "Do the thing", "tags": [], "projectPath": null, "pinned": false,
        "createdAt": "2026-09-01T00:00:00.000Z", "updatedAt": "2026-09-01T00:00:00.000Z", "lastUsedAt": null, "useCount": 0
    });
    record.as_object_mut().unwrap().extend(overrides.as_object().unwrap().clone());
    record
}

fn clock(iso: &str) {
    mock_now(date::parse(iso) as i64);
}

// --- First run / seeding

/// first-run starter prompts are usable global records persisted before mutation
#[rt::test]
async fn starters_are_persisted_global_records() {
    let s = Scratch::new();
    let prompts = s.restarted().await.prompts(None).await;
    assert!(!prompts.is_empty(), "a new library includes starter prompts");
    assert_eq!(ids(&prompts).into_iter().collect::<BTreeSet<_>>().len(), prompts.len());
    for prompt in &prompts {
        assert!(!prompt.title.trim().is_empty() && !prompt.body.trim().is_empty(), "starters can be selected and inserted");
        assert_eq!((&prompt.project_path, &prompt.last_used_at, prompt.use_count), (&None, &None, 0));
    }
    assert_eq!(s.on_disk().await, json!({ "version": 1, "prompts": to_value(&prompts) }));
    assert_eq!(stat(&s.file).await.unwrap().mode & 0o777, 0o600);
}

/// the starters are seeded once: after deleting them, restarts never bring them back
#[rt::test]
async fn starters_are_seeded_once() {
    let s = Scratch::new();
    let first = s.restarted().await;
    for prompt in first.prompts(None).await {
        first.remove(&prompt.id).await.unwrap();
    }
    for boot in 2..4 {
        assert_eq!(s.restarted().await.prompts(None).await, [], "boot {boot} must not re-seed");
    }
    assert_eq!(s.on_disk().await, json!({ "version": 1, "prompts": [] }));
}

// --- A file this build cannot use

/// a corrupt file is moved aside byte for byte, and the library starts empty — not seeded
#[rt::test(paused)]
async fn a_corrupt_file_is_moved_aside() {
    let s = Scratch::new();
    s.root.write("daemon/saved-prompts.json", "{ not json");
    clock("2026-09-27T10:11:12.345Z");
    let service = s.restarted().await;
    assert_eq!(service.prompts(None).await, [], "nothing is seeded over a library that may hold the user's prompts");
    let aside = format!("{}.corrupt-2026-09-27T10-11-12-345Z", s.file);
    assert_eq!(read_file_to_string(&aside).await.unwrap(), "{ not json", "the corrupt file is recoverable, untouched");
    // The empty library is written in its place (the file is the "seeded" marker), so a restart must not seed the starters either.
    assert_eq!(s.on_disk().await, json!({ "version": 1, "prompts": [] }));
    assert_eq!(s.restarted().await.prompts(None).await, []);
}

/// an unknown version, or a file that is not a library at all, is treated as corrupt
#[rt::test]
async fn no_library_is_corrupt() {
    for content in [
        json!({ "version": 2, "prompts": [stored_record(json!({}))] }),
        json!({ "version": 1, "prompts": "all of them" }),
        json!([stored_record(json!({}))]),
        json!(null),
    ] {
        let s = Scratch::new();
        s.write(content.clone());
        assert_eq!(s.restarted().await.prompts(None).await, [], "{content}: starts empty, unseeded");
        let names = s.names().await;
        let aside: Vec<_> = names.iter().filter(|name| name.starts_with("saved-prompts.json.corrupt-")).collect();
        assert_eq!(aside.len(), 1, "{content}: moved aside");
        assert_eq!(read_file_to_string(&s.root.join(&format!("daemon/{}", aside[0]))).await.unwrap(), content.to_string());
    }
}

/// a corrupt file that cannot be moved aside makes the library read-only
#[rt::test]
async fn a_corrupt_file_that_cannot_be_moved() {
    if rt::process::getuid() == 0 {
        return;
    }
    let s = Scratch::new();
    let dir = s.root.join("daemon");
    s.root.write("daemon/saved-prompts.json", "{ not json");
    // A read-only directory: the file can be read but not renamed or replaced.
    chmod(&dir, 0o500).await.unwrap();
    let service = s.restarted().await;

    // Even with the directory writable again, this run saves nothing, and says so: a mutation is refused before it touches memory,
    // never "saved" in memory only.
    chmod(&dir, 0o700).await.unwrap();
    let events = record_events(&service);
    refused(service.add(request("T", None)).await, 503, "SAVED_PROMPTS_UNAVAILABLE");
    assert_eq!(service.prompts(None).await, [], "nothing reached memory");
    assert_eq!(events.borrow().len(), 0);
    assert_eq!(s.text().await, "{ not json", "the original is untouched");
}

/// a file that cannot be READ is left where it is, and the library is read-only
#[rt::test]
async fn an_unreadable_file_is_left() {
    let s = Scratch::new();
    // A directory where the file should be: every read fails (EISDIR), for root too.
    let keep = s.root.write("daemon/saved-prompts.json/keep.txt", "the user's");
    let service = s.restarted().await;
    let events = record_events(&service);
    assert_eq!(service.prompts(None).await, [], "reads still answer: an empty library, not seeded");
    refused(service.add(request("T", None)).await, 503, "SAVED_PROMPTS_UNAVAILABLE");
    refused(service.edit("any", json!({ "title": "x" })).await, 503, "SAVED_PROMPTS_UNAVAILABLE");
    refused(service.mark_used("any").await, 503, "SAVED_PROMPTS_UNAVAILABLE");
    refused(service.remove("any").await, 503, "SAVED_PROMPTS_UNAVAILABLE");
    // A cascade has nothing to remove, and must not fail the delete it follows.
    service.delete_for_project(&s.at("acme/site")).await;
    service.delete_for_workspace(&s.at("acme")).await;
    assert_eq!(events.borrow().len(), 0);
    assert_eq!(s.names().await, ["saved-prompts.json"], "not moved aside");
    assert_eq!(read_file_to_string(&keep).await.unwrap(), "the user's", "not written over");
}

/// an unreadable (permission-denied) library is never moved or replaced
#[rt::test]
async fn a_permission_denied_library() {
    if rt::process::getuid() == 0 {
        return;
    }
    let s = Scratch::new();
    let library = json!({ "version": 1, "prompts": [stored_record(json!({}))] });
    s.write(library.clone());
    chmod(&s.file, 0).await.unwrap();
    let service = s.restarted().await;
    refused(service.add(request("T", None)).await, 503, "SAVED_PROMPTS_UNAVAILABLE");
    chmod(&s.file, 0o600).await.unwrap();
    assert_eq!(s.text().await, library.to_string(), "a possibly-valid library stays exactly as it was");
    assert_eq!(s.names().await, ["saved-prompts.json"], "and where it was");
}

/// the tolerant read sets aside only the malformed prompts, and keeps what a newer build added
#[rt::test]
async fn the_tolerant_read() {
    let s = Scratch::new();
    let long = "x".repeat(480);
    let stamp = "2026-09-01T00:00:00.000Z";
    s.write(json!({ "version": 1, "prompts": [
        stored_record(json!({ "id": "good", "color": "teal" })),
        stored_record(json!({ "id": "" })),
        stored_record(json!({ "id": "bad-title", "title": 42 })),
        stored_record(json!({ "id": "bad-stamp", "createdAt": "yesterday" })),
        "garbage",
        null,
        stored_record(json!({ "id": "good", "title": "A duplicate id keeps the first record" })),
        // Written before the optional fields existed: they default.
        { "id": "minimal", "title": "Minimal", "body": "b", "createdAt": stamp, "updatedAt": stamp },
        // Shape is checked, never the editor's limits: another build's longer title survives.
        stored_record(json!({ "id": "long", "title": long }))
    ] }));
    let service = s.restarted().await;
    let prompts = service.prompts(None).await;
    assert_eq!(ids(&prompts), ["good", "minimal", "long"]);
    assert_eq!(prompts[0].title, "Stored", "the first record for a duplicated id wins");
    assert_eq!(to_value(&prompts[1]), stored_record(json!({ "id": "minimal", "title": "Minimal", "body": "b" })));
    assert_eq!(prompts[2].title, long);
    assert!(!s.names().await.iter().any(|name| name.contains("corrupt")), "a partly bad file is not corrupt");

    // A field this build does not know survives the next rewrite (a rollback must not erase it).
    service.edit("good", json!({ "pinned": true })).await.unwrap();
    assert_eq!(s.on_disk().await["prompts"][0], {
        let mut good = stored_record(json!({ "id": "good", "color": "teal", "pinned": true }));
        good["updatedAt"] = service.get("good").unwrap().updated_at.into();
        good
    });
}

/// entries this build cannot read, and unknown top-level keys, survive every write untouched
#[rt::test]
async fn unreadable_entries_survive_every_write() {
    let s = Scratch::new();
    let site = s.project("acme/site").await;
    // A record in a newer shape (object tags), in a project a cascade will delete, and a second record under an id the library already
    // has (a hand edit).
    let newer = stored_record(json!({ "id": "newer", "projectPath": site, "tags": [{ "name": "Review", "color": "teal" }] }));
    let duplicate = stored_record(json!({ "id": "kept", "title": "A second record under a used id" }));
    let (order, layout) = (json!(["newer", "kept"]), json!({ "collapsed": { "pinned": false }, "width": 320 }));
    s.write(json!({ "version": 1, "order": order, "prompts": [stored_record(json!({ "id": "kept" })), newer, duplicate], "layout": layout }));
    let service = s.restarted().await;
    assert_eq!(ids(&service.prompts(Some(&site)).await), ["kept"], "neither is listed");

    let untouched = async |step: &str| {
        let file = s.on_disk().await;
        assert_eq!(file["order"].to_string(), order.to_string(), "{step}: the unknown key \"order\"");
        assert_eq!(file["layout"].to_string(), layout.to_string(), "{step}: the unknown key \"layout\"");
        let prompts = file["prompts"].as_array().unwrap();
        let last: Vec<_> = prompts[prompts.len() - 2..].iter().map(Value::to_string).collect();
        assert_eq!(last, [newer.to_string(), duplicate.to_string()], "{step}: the unreadable entries, verbatim, after the library");
    };
    let created = service.add(request("New", None)).await.unwrap();
    untouched("create").await;
    service.edit("kept", json!({ "pinned": true })).await.unwrap();
    untouched("update").await;
    service.mark_used(&created.id).await.unwrap();
    untouched("markUsed").await;
    service.remove(&created.id).await.unwrap();
    untouched("delete").await;
    // The cascade cannot read the newer record, so it cannot know it is the project's: it stays.
    service.delete_for_project(&site).await;
    untouched("cascade").await;
    assert_eq!(s.stored_ids().await, ["kept", "newer", "kept"], "the library first, then what this build cannot read");
    // And the next build that CAN read the newer shape still finds everything.
    s.restarted().await;
    untouched("restart").await;
}

// --- Create / validation

/// create answers the whole record, writes it, and announces it
#[rt::test(paused)]
async fn create_answers_writes_and_announces() {
    let s = Scratch::new();
    let now = "2026-09-27T10:00:00.000Z";
    clock(now);
    let service = s.empty().await;
    let events = record_events(&service);
    let created = service.add(json!({ "title": "  Explain  ", "body": "  Explain {project}\n\n", "projectPath": null })).await.unwrap();
    let expected = json!({
        "id": created.id, "title": "Explain", "description": "", "body": "  Explain {project}\n\n", "tags": [], "projectPath": null,
        "pinned": false, "createdAt": now, "updatedAt": now, "lastUsedAt": null, "useCount": 0
    });
    assert_eq!(to_value(&created), expected, "title trimmed; body kept exactly as written; defaults filled");
    assert_eq!(*events.borrow(), [json!({ "type": "upserted", "prompt": expected })]);
    assert_eq!(s.on_disk().await["prompts"], json!([expected]));
    // An omitted projectPath is a global prompt too.
    assert_eq!(service.add(json!({ "title": "No scope", "body": "b" })).await.unwrap().project_path, None);
}

/// field limits are enforced with 400 INVALID_REQUEST
#[rt::test]
async fn field_limits() {
    let s = Scratch::new();
    let service = s.empty().await;
    refused(service.add(json!(null)).await, 400, "INVALID_REQUEST");
    refused(service.add(json!([])).await, 400, "INVALID_REQUEST");
    refused(service.add(json!({ "body": "B" })).await, 400, "INVALID_REQUEST");
    let create = |field: &str, value: Value| {
        let mut fields = request("T", None);
        fields[field] = value;
        let service = service.clone();
        async move { service.add(fields).await }
    };
    for (field, value) in [
        ("title", json!("   ")),
        ("title", json!("t".repeat(121))),
        ("body", json!(7)),
        ("body", json!(" \n\t ")),
        ("body", json!("b".repeat(32_001))),
        ("description", json!(null)),
        ("description", json!("d".repeat(301))),
        ("pinned", json!("true")),
    ] {
        refused(create(field, value).await, 400, "INVALID_REQUEST");
    }
    // The limit applies after trimming.
    assert_eq!(create("title", json!(format!(" {} ", "t".repeat(120)))).await.unwrap().title.len(), 120);
    assert_eq!(create("body", json!("b".repeat(32_000))).await.unwrap().body.len(), 32_000);
    assert_eq!(create("description", json!(format!("  {}\n", "d".repeat(300)))).await.unwrap().description.len(), 300);
    assert!(create("pinned", json!(true)).await.unwrap().pinned);
    refused(create("projectPath", json!(5)).await, 400, "INVALID_PROJECT_PATH");
}

/// tags are trimmed, blanks dropped, deduplicated case-insensitively (first spelling), then limited
#[rt::test]
async fn tags_are_normalized() {
    let s = Scratch::new();
    let service = s.empty().await;
    let with_tags = |tags: Value| {
        let service = service.clone();
        async move { service.add(json!({ "title": "T", "body": "B", "tags": tags })).await.map(|prompt| prompt.tags) }
    };
    let longest = "t".repeat(24);
    let six: Vec<String> = (0..6).map(|i| format!("tag{i}")).collect();
    let plus = |extra: &str| json!([&six[..], &[extra.to_owned()]].concat());
    assert_eq!(with_tags(json!(["  Review ", "review", "", "   ", "Plan", "PLAN", "x"])).await.unwrap(), ["Review", "Plan", "x"]);
    assert_eq!(with_tags(json!([])).await.unwrap().len(), 0);
    assert_eq!(with_tags(json!([format!(" {longest} ")])).await.unwrap(), [longest.clone()]);
    assert_eq!(with_tags(json!(six)).await.unwrap(), six);
    // Duplicates collapse BEFORE the count: seven spellings of six tags are fine.
    assert_eq!(with_tags(plus("TAG0")).await.unwrap(), six);
    for bad in [json!([format!("{longest}t")]), plus("one-more"), json!("Review"), json!(["ok", 3])] {
        refused(with_tags(bad).await, 400, "INVALID_REQUEST");
    }
}

/// a create past the library limit is a 409 SAVED_PROMPTS_FULL
#[rt::test]
async fn a_full_library() {
    let s = Scratch::new();
    let mut prompts: Vec<Value> = (0..999).map(|i| stored_record(json!({ "id": format!("p-{i}") }))).collect();
    // What this build cannot read takes no slot: it is not in the library.
    prompts.extend([json!("garbage"), stored_record(json!({ "id": "newer", "tags": [{ "name": "Review" }] }))]);
    s.write(json!({ "version": 1, "prompts": prompts }));
    let service = s.restarted().await;
    let events = record_events(&service);
    service.add(request("The last slot", None)).await.unwrap();
    refused(service.add(request("One too many", None)).await, 409, "SAVED_PROMPTS_FULL");
    assert_eq!(events.borrow().len(), 1, "a refused create announces nothing");
    assert_eq!(s.stored_ids().await.len(), 1_002, "the unreadable two are still in the file");
    service.remove("p-0").await.unwrap();
    service.add(request("Room again", None)).await.unwrap();
}

// --- Update / used / delete

/// update changes only what the patch names, stamps updatedAt, and announces it
#[rt::test(paused)]
async fn update_changes_only_the_patch() {
    let s = Scratch::new();
    clock("2026-09-27T10:00:00.000Z");
    let service = s.without_git().await;
    let project = s.project("acme/site").await;
    let original = service.add(json!({ "title": "T", "body": "B", "tags": ["a"], "projectPath": null })).await.unwrap();
    let id = original.id.as_str();
    let events = record_events(&service);

    advance(60_000).await;
    let updated = service.edit(id, json!({ "title": " Renamed ", "tags": ["b", "B"], "projectPath": project })).await.unwrap();
    assert_eq!((updated.title.as_str(), updated.body.as_str()), ("Renamed", "B"), "the body is untouched");
    assert_eq!(updated.tags, ["b"]);
    assert_eq!(updated.project_path.as_ref(), Some(&project), "moved into the project");
    assert_eq!((&updated.created_at, updated.updated_at.as_str()), (&original.created_at, "2026-09-27T10:01:00.000Z"));
    assert_eq!(*events.borrow(), [json!({ "type": "upserted", "prompt": to_value(&updated) })]);

    // Back to global.
    advance(60_000).await;
    assert_eq!(service.edit(id, json!({ "projectPath": null })).await.unwrap().project_path, None);

    // A patch that changes nothing is not an edit: same record, no stamp, no write, no event.
    let previous = service.get(id).unwrap();
    events.borrow_mut().clear();
    advance(60_000).await;
    assert_eq!(service.edit(id, json!({ "title": "Renamed", "tags": ["b"], "pinned": false })).await.unwrap(), previous);
    assert_eq!(events.borrow().len(), 0);

    refused(service.edit(id, json!({ "title": "" })).await, 400, "INVALID_REQUEST");
    refused(service.edit(id, json!({ "projectPath": "/etc" })).await, 400, "INVALID_PROJECT_PATH");
    refused(service.edit("nope", json!({ "title": "x" })).await, 404, "SAVED_PROMPT_NOT_FOUND");
    // An unknown id is a 404 even when the patch is also bad.
    refused(service.edit("nope", json!({ "title": "" })).await, 404, "SAVED_PROMPT_NOT_FOUND");
    assert_eq!(s.restarted().await.get(id).unwrap().title, "Renamed", "persisted");
}

/// marking a prompt used stamps lastUsedAt and counts, without touching updatedAt
#[rt::test(paused)]
async fn marking_a_prompt_used() {
    let s = Scratch::new();
    clock("2026-09-27T10:00:00.000Z");
    let service = s.empty().await;
    let created = service.add(request("T", None)).await.unwrap();
    let events = record_events(&service);
    advance(60_000).await;
    assert_eq!(service.mark_used(&created.id).await.unwrap().use_count, 1);
    advance(60_000).await;
    let twice = service.mark_used(&created.id).await.unwrap();
    assert_eq!((twice.use_count, twice.last_used_at.as_deref()), (2, Some("2026-09-27T10:02:00.000Z")));
    assert_eq!(twice.updated_at, created.updated_at, "using a prompt is not editing it");
    assert_eq!(events.borrow().iter().map(|event| &event["type"]).collect::<Vec<_>>(), ["upserted", "upserted"]);
    refused(service.mark_used("nope").await, 404, "SAVED_PROMPT_NOT_FOUND");
    assert_eq!(s.restarted().await.get(&created.id).unwrap().use_count, 2, "persisted");
}

/// delete removes the prompt, writes, and announces its id and scope
#[rt::test]
async fn delete_removes_and_announces() {
    let s = Scratch::new();
    let service = s.empty().await;
    let project = s.project("acme/site").await;
    let kept = service.add(request("Kept", None)).await.unwrap();
    let gone = service.add(request("Gone", Some(&project))).await.unwrap();
    let events = record_events(&service);
    service.remove(&gone.id).await.unwrap();
    assert_eq!(*events.borrow(), [deleted(&gone.id, Some(&project))]);
    assert_eq!(ids(&service.prompts(Some(&project)).await), [&kept.id]);
    assert_eq!(s.stored_ids().await, [kept.id.as_str()]);
    refused(service.remove(&gone.id).await, 404, "SAVED_PROMPT_NOT_FOUND");
}

/// overlapping mutations are all on disk, in their final state
#[rt::test]
async fn overlapping_mutations() {
    let s = Scratch::new();
    let service = s.empty().await;
    let on = || service.clone();
    let creates = (0..25).map(|i| (on(), request(&format!("P{i}"), None))).map(|(service, prompt)| async move { service.add(prompt).await });
    let created = all(creates).await.unwrap();
    let ids = |range: std::ops::Range<usize>| created[range].iter().map(|prompt| (on(), prompt.id.clone())).collect::<Vec<_>>();
    all(ids(0..10).into_iter().map(|(service, id)| async move { service.mark_used(&id).await })).await.unwrap();
    // An earlier write is still pending while the deletions queue: none may pass it.
    let earlier = Deferred::<()>::new();
    *service.writes.borrow_mut() = earlier.promise();
    let deletions = ids(20..25).into_iter().map(|(service, id)| async move { service.remove(&id).await });
    let deleted: Vec<_> = deletions.map(rt::spawn).collect();
    let before = s.text().await;
    // File work of its own, in which a deletion that did not wait would land.
    for _ in 0..50 {
        s.root.write("daemon/other", "x");
        assert_eq!(s.text().await, before, "a deletion was written ahead of the earlier write");
    }
    assert!(service.prompts.borrow().len() == 20 && !deleted.iter().any(Promise::is_settled), "the deletions wait for the earlier write");
    earlier.resolve(());
    all(deleted).await.unwrap();

    let reloaded = s.restarted().await;
    assert_eq!(reloaded.prompts(None).await.len(), 20);
    for (i, prompt) in created.iter().enumerate() {
        let expected = if i >= 20 { None } else { Some(i64::from(i < 10)) };
        assert_eq!(reloaded.get(&prompt.id).map(|prompt| prompt.use_count), expected, "P{i}");
    }
}

// --- Project scope

/// a project path must be `<workspaces>/<workspace>/<project>`, inside the sandbox, an existing directory
#[rt::test]
async fn project_paths() {
    let s = Scratch::new();
    let service = s.empty().await;
    let site = s.project("acme/site").await;
    let outside = s.root.join("outside/proj");
    mkdir(&outside, MkdirOptions::RECURSIVE).await.unwrap();
    s.root.write("workspaces/acme/notes.md", "not a project");
    symlink(&outside, &s.at("acme/escape")).await.unwrap();
    symlink(&site, &s.at("acme/alias")).await.unwrap();

    // Accepted, and stored spelled the way the client spells the project (never the realpath).
    let resolved = |path: String| {
        let service = service.clone();
        async move { service.resolve_project_path(&json!(path)).await.unwrap() }
    };
    assert_eq!(resolved(site.clone()).await, site);
    assert_eq!(resolved(format!("{site}/")).await, site, "no trailing slash");
    assert_eq!(resolved(format!("{}/acme/x/../site", s.workspaces_dir)).await, site);
    assert_eq!(resolved(s.at("acme/alias")).await, s.at("acme/alias"), "a symlink inside the sandbox keeps its own path");

    for value in [
        json!("acme/site"),
        json!(""),
        json!(42),
        json!(s.workspaces_dir),
        json!(s.at("acme")),
        json!(s.at("acme/site/src")),
        json!(outside),
        json!(format!("{}/acme/../../outside/proj", s.workspaces_dir)),
        json!(s.at("acme/.git")),
        json!(s.at("acme/escape")),
        json!(s.at("acme/ghost")),
        json!(s.at("acme/notes.md")),
    ] {
        refused(service.resolve_project_path(&value).await, 400, "INVALID_PROJECT_PATH");
        refused(service.add(json!({ "title": "T", "body": "B", "projectPath": value })).await, 400, "INVALID_PROJECT_PATH");
    }
    assert_eq!(service.prompts(None).await, [], "no refused create stored anything");
}

/// list answers the global prompts plus the named project's own, and validates the project
#[rt::test]
async fn list_by_project() {
    let s = Scratch::new();
    let service = s.empty().await;
    let site = s.project("acme/site").await;
    let docs = s.project("acme/docs").await;
    let global = service.add(request("Global", None)).await.unwrap();
    let mine = service.add(request("Site", Some(&format!("{site}/")))).await.unwrap();
    service.add(request("Docs", Some(&docs))).await.unwrap();
    assert_eq!(mine.project_path.as_ref(), Some(&site));
    assert_eq!(ids(&service.prompts(None).await), [&global.id]);
    assert_eq!(ids(&service.prompts(Some(&site)).await), [&global.id, &mine.id]);
    refused(service.list(Some(&s.root.join("outside")), Default::default()).await, 400, "INVALID_PROJECT_PATH");
    // A project that is gone is no longer a valid scope.
    rt::fs::rm(&site, RECURSIVE).await.unwrap();
    refused(service.list(Some(&site), Default::default()).await, 400, "INVALID_PROJECT_PATH");
}

/// project prompts are shared by normalized origin across checkouts and workspaces
#[rt::test]
async fn prompts_are_shared_by_origin() {
    let s = Scratch::new();
    let (site, clone, unrelated) = (s.project("acme/site").await, s.project("other/site2").await, s.project("acme/unrelated").await);
    repository(&site, "git@github.com:Acme/Site.git").await;
    repository(&clone, "https://github.com/acme/site/").await;
    repository(&unrelated, "https://github.com/elsewhere/site.git").await;
    let service = s.empty().await;
    let global = service.add(request("Global", None)).await.unwrap();
    let shared = service.add(request("Shared", Some(&site))).await.unwrap();
    let from_clone = service.add(request("Clone", Some(&clone))).await.unwrap();

    assert_eq!(repo_key(&shared), Some("github.com/acme/site"));
    for path in [&site, &clone] {
        let listed = service.list(Some(path), Default::default()).await.unwrap();
        assert_eq!(listed.project_repo_key.as_deref(), Some("github.com/acme/site"));
        assert_eq!(listed.prompts, [global.clone(), shared.clone(), from_clone.clone()]);
    }
    assert_eq!(service.prompts(Some(&unrelated)).await, [global.clone()]);
    assert_eq!(service.prompts(None).await, [global.clone()]);

    service.edit(&shared.id, json!({ "title": "Edited", "pinned": true })).await.unwrap();
    let used = service.mark_used(&shared.id).await.unwrap();
    assert_eq!((used.title.as_str(), used.use_count), ("Edited", 1));
    assert_eq!(service.prompts(Some(&clone)).await[1], used);
    service.remove(&shared.id).await.unwrap();
    assert_eq!(service.prompts(Some(&site)).await, [global, from_clone]);
}

/// legacy prompts gain durable repository scope without losing fields or metadata
#[rt::test]
async fn legacy_prompts_gain_a_repository() {
    let s = Scratch::new();
    let (site, clone) = (s.project("acme/site").await, s.project("other/site2").await);
    repository(&site, "https://test-token@github.com/acme/site.git").await;
    repository(&clone, "ssh://git@github.com/acme/site.git").await;
    let record = json!({ "projectPath": site, "useCount": 7, "color": "teal" });
    let unknown = json!({ "id": "future", "future": true });
    s.write(json!({ "version": 1, "prompts": [stored_record(record.clone()), unknown], "layout": { "width": 320 } }));
    let service = s.restarted().await;
    let mut migrated = stored_record(record);
    migrated["repoKey"] = "github.com/acme/site".into();
    assert_eq!(to_value(&service.prompts(Some(&clone)).await), json!([migrated]));
    assert_eq!(s.on_disk().await, json!({ "version": 1, "prompts": [migrated, unknown], "layout": { "width": 320 } }));
    assert!(!s.text().await.contains("test-token"));

    rt::fs::rm(&site, RECURSIVE).await.unwrap();
    service.delete_for_project(&site).await;
    service.delete_for_workspace(&s.at("acme")).await;
    let restarted = s.restarted().await;
    assert_eq!(to_value(&restarted.prompts(Some(&clone)).await), json!([migrated]), "scope survives losing the original checkout");
}

/// a remote added after saving shares the prompt; moving scope resets repository identity
#[rt::test]
async fn a_remote_added_after_saving() {
    let s = Scratch::new();
    let (site, clone, other) = (s.project("acme/site").await, s.project("acme/site2").await, s.project("acme/other").await);
    let service = s.empty().await;
    let saved = service.add(request("T", Some(&site))).await.unwrap();
    repository(&site, "git@github.com:acme/site.git").await;
    repository(&clone, "https://github.com/acme/site.git").await;
    repository(&other, "https://github.com/acme/other.git").await;
    let events = record_events(&service);
    assert_eq!(ids(&service.prompts(Some(&clone)).await), [&saved.id]);
    assert_eq!(events.borrow()[0]["type"], "upserted", "clients hear the repository binding");

    run(&site, &["remote", "set-url", "origin", "https://github.com/acme/other.git"]).await;
    // Its own folder still lists it (a stale key never orphans a prompt); the key itself is not rewritten.
    let listed = service.prompts(Some(&site)).await;
    assert_eq!((ids(&listed), repo_key(&listed[0])), (vec![saved.id.as_str()], Some("github.com/acme/site")));
    assert_eq!(ids(&service.prompts(Some(&clone)).await), [&saved.id]);
    let moved = service.edit(&saved.id, json!({ "projectPath": other })).await.unwrap();
    assert_eq!(repo_key(&moved), Some("github.com/acme/other"));
    assert_eq!(service.prompts(Some(&clone)).await, []);
    assert_eq!(service.prompts(Some(&site)).await, [moved]);
    let global = service.edit(&saved.id, json!({ "projectPath": null })).await.unwrap();
    assert_eq!(to_value(&global)["repoKey"], json!(null));
    assert_eq!(global.repo_key, Some(None));
    assert_eq!(service.prompts(None).await, [global]);
}

/// repository migration never reads Git config outside the project sandbox
#[rt::test]
async fn migration_stays_in_the_sandbox() {
    let s = Scratch::new();
    let site = s.project("acme/site").await;
    let (outside, escaped) = (s.root.join("outside"), s.at("acme/escape"));
    mkdir(&outside, MkdirOptions::RECURSIVE).await.unwrap();
    symlink(&outside, &escaped).await.unwrap();
    let mut records =
        [("valid", &site), ("outside", &outside), ("escaped", &escaped)].map(|(id, path)| stored_record(json!({ "id": id, "projectPath": path })));
    s.write(json!({ "version": 1, "prompts": records }));
    let reads = Rc::new(RefCell::new(Vec::new()));
    let log = reads.clone();
    let git = FakeGit::new(move |path| {
        log.borrow_mut().push(path.to_owned());
        Some("https://github.com/acme/site.git".to_owned())
    });
    s.service_with(Some(Rc::new(git))).load().await;
    assert_eq!(*reads.borrow(), [site]);
    records[0]["repoKey"] = "github.com/acme/site".into();
    assert_eq!(s.on_disk().await["prompts"], json!(records));
}

/// repository prompts are shared with Git worktrees
#[rt::test]
async fn prompts_are_shared_with_worktrees() {
    let s = Scratch::new();
    let site = s.project("acme/site").await;
    let worktree = s.at("acme/site2");
    repository(&site, "git@github.com:acme/site.git").await;
    run(&site, &["-c", "user.name=Test", "-c", "user.email=test@example.test", "commit", "--allow-empty", "-qm", "Initial"]).await;
    run(&site, &["worktree", "add", "-qb", "feature", &worktree]).await;
    let service = s.empty().await;
    let saved = service.add(request("T", Some(&site))).await.unwrap();
    assert_eq!(service.prompts(Some(&worktree)).await, [saved]);
}

/// only a project that is its repository's top level has a repository key: a plain folder inside a repository, or a repository without
/// an origin, keeps folder scope
#[rt::test]
async fn only_a_top_level_has_a_repository_key() {
    let s = Scratch::new();
    let site = s.project("acme/site").await;
    repository(&site, "git@github.com:acme/site.git").await;
    // The workspace directory is itself a repository with an origin; `plain` is a folder inside it.
    repository(&s.at("acme"), "git@github.com:acme/monorepo.git").await;
    let (plain, sibling, bare) = (s.project("acme/plain").await, s.project("acme/plain-2").await, s.project("acme/bare").await);
    run(&bare, &["init", "-q", &bare]).await;
    // A symlinked spelling of a top-level checkout still counts (compared after realpath).
    let link = s.at("acme/site-link");
    symlink(&site, &link).await.unwrap();
    let service = s.empty().await;
    for project in [&site, &link] {
        let listed = service.list(Some(project), Default::default()).await.unwrap();
        assert_eq!(listed.project_repo_key.as_deref(), Some("github.com/acme/site"));
    }
    for project in [&plain, &bare] {
        assert_eq!(service.list(Some(project), Default::default()).await.unwrap().project_repo_key, None, "{project}");
        assert_eq!(service.add(request("F", Some(project))).await.unwrap().repo_key, None, "{project}");
    }
    // So the two plain folders share nothing: each lists only its own folder prompt.
    service.add(request("Sibling", Some(&sibling))).await.unwrap();
    let listed = service.prompts(Some(&plain)).await;
    assert_eq!(listed.iter().map(|prompt| prompt.project_path.as_ref()).collect::<Vec<_>>(), [Some(&plain)]);
    assert_eq!(repo_key(&service.add(request("R", Some(&site))).await.unwrap()), Some("github.com/acme/site"));
}

/// a stale stored key never orphans a prompt: its own folder lists it, other checkouts of the folder's repository do not, nothing is
/// rewritten
#[rt::test]
async fn a_stale_key_never_orphans_a_prompt() {
    let s = Scratch::new();
    let (site, clone) = (s.project("acme/site").await, s.project("other/site2").await);
    repository(&site, "git@github.com:acme/site.git").await;
    repository(&clone, "https://github.com/acme/site.git").await;
    let stale = stored_record(json!({ "id": "stale", "projectPath": site, "repoKey": "github.com/acme/old-name" }));
    s.write(json!({ "version": 1, "prompts": [stale] }));
    let service = s.restarted().await;
    let listed = service.list(Some(&site), Default::default()).await.unwrap();
    assert_eq!(listed.project_repo_key.as_deref(), Some("github.com/acme/site"));
    assert_eq!(ids(&listed.prompts), ["stale"]);
    assert_eq!(service.prompts(Some(&clone)).await, [], "the key is not the clone's: nothing shared");
    assert_eq!(s.on_disk().await["prompts"], json!([stale]), "no data rewrite");
}

/// a read-only list upgrades no record (no write, no event); a normal list then binds it
#[rt::test]
async fn a_read_only_list_binds_nothing() {
    let s = Scratch::new();
    // Saved while the folder existed; missing at load, so the library could not key it then.
    let late = s.at("acme/late");
    let legacy = stored_record(json!({ "id": "legacy", "projectPath": late }));
    s.write(json!({ "version": 1, "prompts": [legacy] }));
    let service = s.restarted().await;
    s.project("acme/late").await;
    repository(&late, "git@github.com:acme/late.git").await;
    let events = record_events(&service);
    let looked = service.list(Some(&late), SavedPromptListOptions { read_only: true }).await.unwrap();
    assert_eq!(looked.project_repo_key.as_deref(), Some("github.com/acme/late"));
    assert_eq!((ids(&looked.prompts), &looked.prompts[0].repo_key), (vec!["legacy"], &None));
    assert_eq!(events.borrow().len(), 0);
    assert_eq!(s.on_disk().await["prompts"], json!([legacy]));
    service.prompts(Some(&late)).await;
    assert_eq!(repo_key(&service.get("legacy").unwrap()), Some("github.com/acme/late"));
    assert_eq!(events.borrow().len(), 1);
}

/// deleting a project or a workspace takes its folder prompts along, announcing each one
#[rt::test]
async fn cascades() {
    let s = Scratch::new();
    let service = s.empty().await;
    let (site, docs, other) = (s.project("acme/site").await, s.project("acme/docs").await, s.project("other/site").await);
    // A workspace whose name merely starts with "acme" is a different workspace.
    let lookalike = s.project("acme2/site").await;
    let mut created = Vec::new();
    for (title, project) in
        [("Global", None), ("Site A", Some(&site)), ("Site B", Some(&site)), ("Docs", Some(&docs)), ("Other", Some(&other)), ("Lookalike", Some(&lookalike))]
    {
        created.push(service.add(request(title, project.map(String::as_str))).await.unwrap().id);
    }
    let [global, site_a, site_b, docs_a, other_a, lookalike_a] = created.try_into().unwrap();
    let events = record_events(&service);

    service.delete_for_project(&site).await;
    assert_eq!(events.take(), [deleted(&site_a, Some(&site)), deleted(&site_b, Some(&site))]);
    assert_eq!(s.stored_ids().await, [&*global, &*docs_a, &*other_a, &*lookalike_a]);
    service.delete_for_workspace(&s.at("acme")).await;
    assert_eq!(events.take(), [deleted(&docs_a, Some(&docs))]);
    service.delete_for_project(&site).await;
    service.delete_for_workspace(&s.at("nothing-here")).await;
    assert_eq!(events.borrow().len(), 0, "a cascade with nothing to remove announces nothing");
    assert_eq!(s.restarted().await.all_ids(), [global, other_a, lookalike_a]);
}

// --- The bus

/// upserts and deletions reach the /events bus on the saved-prompts channel
#[rt::test]
async fn events_reach_the_bus() {
    let s = Scratch::new();
    let service = s.empty().await;
    let broadcaster = Rc::new(Broadcaster::new());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let log = seen.clone();
    broadcaster.add(sink(move |data| {
        let event = json::parse(data)?;
        log.borrow_mut().push(json!({ "channel": event["channel"], "type": event["type"], "payload": event["payload"] }));
        Ok(())
    }));
    publish_saved_prompt_events(&service, broadcaster);
    let created = service.add(request("T", None)).await.unwrap();
    service.remove(&created.id).await.unwrap();
    assert_eq!(
        *seen.borrow(),
        [
            json!({ "channel": "saved-prompts", "type": "savedPrompt.upserted", "payload": to_value(&created) }),
            json!({ "channel": "saved-prompts", "type": "savedPrompt.deleted", "payload": { "id": created.id, "projectPath": null } }),
        ]
    );
}

// --- Who created it (unified MCP design 2026-10-15 D-16)

fn agent() -> CallerPrincipal {
    CallerPrincipal::Agent(AgentPrincipal {
        thread_id: "t-1".into(),
        project_path: "/w/acme/api".into(),
        agent: Some("claude".into()),
        title: Some("Fix auth".into()),
        ..Default::default()
    })
}

/// createdBy is derived from the principal: an agent's create is stamped, the user's and an external client's are not
#[rt::test]
async fn created_by_follows_the_principal() {
    let s = Scratch::new();
    let service = s.empty().await;
    let by_agent = service.create(&request("A", None), &agent()).await.unwrap();
    let stamp = json!({ "kind": "agent", "threadId": "t-1", "agent": "claude", "title": "Fix auth" });
    assert_eq!(to_value(&by_agent)["createdBy"], stamp);
    // A body field naming createdBy is ignored, whoever sends it.
    let forged = json!({ "title": "U", "body": "u", "projectPath": null, "createdBy": { "kind": "agent", "threadId": "x" } });
    assert_eq!(to_value(&service.add(forged).await.unwrap()).get("createdBy"), None, "the user's create carries none");
    let external = CallerPrincipal::External { credential_id: Some("cred_1".into()) };
    assert_eq!(to_value(&service.create(&request("E", None), &external).await.unwrap()).get("createdBy"), None);
    assert_eq!(s.on_disk().await["prompts"][0]["createdBy"], stamp, "persisted");
    // A later edit never changes it.
    assert_eq!(service.edit(&by_agent.id, json!({ "title": "A2" })).await.unwrap().created_by, by_agent.created_by);
}

/// pinning an agent-created prompt is the user's alone: 403 AGENT_PROMPT_PIN_REFUSED for agents and external clients
#[rt::test]
async fn pinning_an_agent_prompt() {
    let s = Scratch::new();
    let service = s.empty().await;
    let pin = |id: &str, patch: Value, principal: CallerPrincipal| {
        let (service, id) = (service.clone(), id.to_owned());
        async move { service.update(&id, &patch, &principal, WriteOptions::default()).await }
    };
    let mut pinned = request("A", None);
    pinned["pinned"] = true.into();
    refused(service.create(&pinned, &agent()).await, 403, "AGENT_PROMPT_PIN_REFUSED");
    assert_eq!(service.prompts(None).await, [], "nothing was created");
    let prompt = service.create(&request("A", None), &agent()).await.unwrap();
    refused(pin(&prompt.id, json!({ "pinned": true }), agent()).await, 403, "AGENT_PROMPT_PIN_REFUSED");
    refused(pin(&prompt.id, json!({ "pinned": true, "title": "x" }), EXTERNAL).await, 403, "AGENT_PROMPT_PIN_REFUSED");
    assert_eq!(service.get(&prompt.id).unwrap().title, "A", "a refused patch changes nothing");
    // The user pins it; anyone may unpin.
    assert!(pin(&prompt.id, json!({ "pinned": true }), USER).await.unwrap().pinned);
    assert!(!pin(&prompt.id, json!({ "pinned": false }), agent()).await.unwrap().pinned);
    // A user-created prompt pins from any caller.
    let mine = service.add(request("U", None)).await.unwrap();
    assert!(pin(&mine.id, json!({ "pinned": true }), EXTERNAL).await.unwrap().pinned);
}

/// createdBy tolerance: a newer kind, unknown fields and a null survive the read and every rewrite
#[rt::test]
async fn created_by_tolerance() {
    let s = Scratch::new();
    let by_agent = json!({ "kind": "agent", "threadId": "t-9", "agent": "codex", "title": "T", "model": "gpt" });
    let by_workflow = json!({ "kind": "workflow", "workflowId": "wf_1" });
    let broken = stored_record(json!({ "id": "broken", "createdBy": "agent" }));
    s.write(json!({ "version": 1, "prompts": [
        stored_record(json!({ "id": "agent", "createdBy": by_agent })),
        stored_record(json!({ "id": "newer", "createdBy": by_workflow })),
        stored_record(json!({ "id": "null", "createdBy": null })),
        broken
    ] }));
    let service = s.restarted().await;
    assert_eq!(ids(&service.prompts(None).await), ["agent", "newer", "null"], "a non-object createdBy sets the record aside");
    assert_eq!(service.get("null").unwrap().created_by, None, "null reads as absent (the user's)");
    // A newer build's kind reads as the user's: anyone may pin it.
    let pin = json!({ "pinned": true });
    assert!(service.update("newer", &pin, &agent(), WriteOptions::default()).await.unwrap().pinned);
    refused(service.update("agent", &pin, &agent(), WriteOptions::default()).await, 403, "AGENT_PROMPT_PIN_REFUSED");
    service.edit("agent", json!({ "title": "Renamed" })).await.unwrap();
    let disk = s.on_disk().await;
    let stored = |id: &str| disk["prompts"].as_array().unwrap().iter().find(|prompt| prompt["id"] == id).unwrap();
    assert_eq!(stored("agent")["createdBy"], by_agent);
    assert_eq!(stored("newer")["createdBy"], by_workflow);
    assert_eq!(*stored("broken"), broken, "kept verbatim");
    assert_eq!(stored("null").get("createdBy"), None, "rewritten as absent");
}

/// A workflow whose agent block uses saved prompt `prompt_id`.
fn using_workflow(id: &str, prompt_id: &str) -> Rc<Workflow> {
    let stamp = "2026-10-16T10:00:00.000Z";
    let node = |id: &str, kind: &str, config: Value| json!({ "id": id, "name": id, "type": kind, "position": { "x": 0, "y": 0 }, "config": config });
    let config = json!({ "prompt": { "kind": "saved", "promptId": prompt_id }, "chain": [{ "agent": "claude", "model": "opus" }] });
    let workflow = json!({
        "id": id, "name": id, "enabled": false, "revision": 0, "project": { "kind": "existing", "projectPath": "/w/acme/site" },
        "settings": { "overlap": "skip", "maxConcurrent": 2, "timezone": "UTC", "notify": { "onFailure": true, "onSuccess": false }, "keepFailedTempDays": 3 },
        "nodes": [node("t", "trigger.manual", json!({})), node("n", "agent", config)], "edges": [], "createdAt": stamp, "updatedAt": stamp
    });
    let file = parse_workflows_file(&json!({ "version": 1, "workflows": [workflow] })).unwrap();
    assert!(file.rejected.is_empty(), "{:?}", file.rejected);
    Rc::new(file.workflows.into_iter().next().unwrap())
}

struct Routes {
    s: Scratch,
    service: Rc<SavedPromptsService>,
    index: Rc<WorkflowReferenceIndex>,
    app: Fastify,
    prompt: SavedPrompt,
}
impl Routes {
    /// `on_git_read`: the library's Git read is an await inside the write, so a hook there lands a concurrent save mid-write.
    async fn new(on_git_read: impl Fn() + 'static) -> Self {
        let s = Scratch::new();
        s.write(json!({ "version": 1, "prompts": [] }));
        let git = FakeGit::new(move |_| {
            on_git_read();
            None
        });
        let service = s.service_with(Some(Rc::new(git)));
        service.load().await;
        let index = Rc::new(WorkflowReferenceIndex::new());
        index.rebuild(ReferenceIndexSource::default());
        let known = index.clone();
        let app = routes(&service, Some(Rc::new(move || Some(known.clone())))).await;
        let prompt = service.add(request("T", None)).await.unwrap();
        Self { s, service, index, app, prompt }
    }
    async fn put(&self, payload: Value) -> InjectResponse {
        put(&self.app, &self.prompt.id, payload).await
    }
    fn stored(&self) -> Option<SavedPrompt> {
        self.service.get(&self.prompt.id)
    }
    /// The prompt is used by `wf_1`, and maybe by a record this build cannot read.
    fn unknown_uses(&self) {
        let unreadable = json!({ "id": "wf_x", "nodes": [{ "config": { "prompt": { "promptId": self.prompt.id } } }] });
        self.index.rebuild(ReferenceIndexSource { workflows: &[using_workflow("wf_1", &self.prompt.id)], unreadable: &[unreadable], unavailable: None });
    }
}
async fn routes(service: &Rc<SavedPromptsService>, workflow_references: Option<Rc<dyn Fn() -> Option<Rc<WorkflowReferenceIndex>>>>) -> Fastify {
    let app = Fastify::new(FastifyOptions::default());
    register_saved_prompt_routes(&app, SavedPromptRoutesDeps { service: service.clone(), workflow_references, workspaces_dir: None });
    app.ready().await.unwrap();
    app
}
async fn put(app: &Fastify, id: &str, payload: Value) -> InjectResponse {
    app.inject(Inject::put(format!("/api/saved-prompts/{id}")).payload(payload)).await.unwrap()
}
async fn delete(app: &Fastify, id: &str, query: &str) -> i64 {
    app.inject(Inject::delete(format!("/api/saved-prompts/{id}{query}"))).await.unwrap().status_code
}
async fn get(app: &Fastify, url: &str) -> Value {
    app.inject(url).await.unwrap().json().unwrap()
}
fn uses_changed(response: &InjectResponse) {
    assert_eq!((response.status_code, &response.json().unwrap()["code"]), (409, &json!("WORKFLOW_USES_CHANGED")), "{}", response.body());
}

/// expectWorkflowUses on PUT and DELETE: refused 409 WORKFLOW_USES_CHANGED, nothing saved, unless the index's uses are exactly those;
/// without it (the UI) nothing changes
#[rt::test]
async fn expect_workflow_uses() {
    let r = Routes::new(|| {}).await;
    r.index.set(&using_workflow("wf_1", &r.prompt.id));
    uses_changed(&r.put(json!({ "title": "Changed", "expectWorkflowUses": [] })).await);
    assert_eq!(r.stored().unwrap().title, "T");
    let matching = r.put(json!({ "title": "Changed", "expectWorkflowUses": ["wf_1"] })).await;
    assert_eq!((matching.status_code, &matching.json().unwrap()["title"]), (200, &json!("Changed")));
    assert_eq!(to_value(&r.stored().unwrap()).get("expectWorkflowUses"), None, "a precondition, never a stored field");
    assert_eq!(r.put(json!({ "title": "From the rail" })).await.status_code, 200, "the UI sends none: unchanged behaviour");
    assert_eq!(r.put(json!({ "title": "x", "expectWorkflowUses": "wf_1" })).await.status_code, 400);
    // Unknown uses (a record this build cannot read mentions the prompt): refused even when the list "matches".
    r.unknown_uses();
    assert_eq!(r.put(json!({ "title": "y", "expectWorkflowUses": ["wf_1"] })).await.status_code, 409);
    r.index.rebuild(ReferenceIndexSource { workflows: &[using_workflow("wf_1", &r.prompt.id)], ..Default::default() });
    assert_eq!(delete(&r.app, &r.prompt.id, "?expectWorkflowUses=").await, 409);
    assert!(r.stored().is_some(), "not deleted");
    assert_eq!(delete(&r.app, &r.prompt.id, "?expectWorkflowUses=wf_1").await, 204);
    assert_eq!(r.stored(), None);
    r.app.close().await.unwrap();
}

/// expectWorkflowUses race: a workflow saved while the write awaits is seen in the write's own step, and the write is refused
#[rt::test]
async fn expect_workflow_uses_race() {
    let land: Rc<RefCell<Option<Box<dyn FnOnce()>>>> = Rc::default();
    let hook = land.clone();
    let r = Routes::new(move || {
        if let Some(land) = hook.take() {
            land();
        }
    })
    .await;
    let site = r.s.project("acme/site").await;
    // The checks before the write passed (no use); the move's own await is where the save lands.
    let (index, late) = (r.index.clone(), using_workflow("wf_late", &r.prompt.id));
    *land.borrow_mut() = Some(Box::new(move || index.set(&late)));
    uses_changed(&r.put(json!({ "title": "Moved", "projectPath": site, "expectWorkflowUses": [] })).await);
    assert_eq!(r.stored().unwrap(), r.prompt, "nothing saved");
    r.app.close().await.unwrap();
}

/// expectWorkflowUses with no workflow index: refused 409, never read as no uses; a write without it goes through
#[rt::test]
async fn expect_workflow_uses_without_an_index() {
    let s = Scratch::new();
    let service = s.empty().await;
    let app = routes(&service, None).await;
    let prompt = service.add(request("T", None)).await.unwrap();
    uses_changed(&put(&app, &prompt.id, json!({ "title": "x", "expectWorkflowUses": [] })).await);
    assert_eq!(delete(&app, &prompt.id, "?expectWorkflowUses=").await, 409);
    assert_eq!(service.get(&prompt.id).unwrap().title, "T");
    assert_eq!(put(&app, &prompt.id, json!({ "title": "UI" })).await.status_code, 200);
    app.close().await.unwrap();
}

/// list rows carry usesUnknown when the index cannot tell which workflows use a prompt, and only then
#[rt::test]
async fn list_rows_carry_uses_unknown() {
    let r = Routes::new(|| {}).await;
    let other = r.service.add(request("Other", None)).await.unwrap();
    r.unknown_uses();
    let rows = get(&r.app, "/api/saved-prompts").await;
    let row = |id: &str| rows["prompts"].as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(row(&r.prompt.id)["usesUnknown"], true);
    assert_eq!(row(&r.prompt.id)["usedByWorkflows"], json!([{ "workflowId": "wf_1", "name": "wf_1" }]));
    assert_eq!(row(&other.id).get("usesUnknown"), None);
    assert_eq!(get(&r.app, &format!("/api/saved-prompts/{}", r.prompt.id)).await["usesUnknown"], true);
    let omitted = get(&r.app, "/api/saved-prompts?usedByWorkflows=omit").await;
    assert!(!omitted.to_string().contains("usesUnknown"), "omit: the caller reads the index itself");
    r.app.close().await.unwrap();
}
