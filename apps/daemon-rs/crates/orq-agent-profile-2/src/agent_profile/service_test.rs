//! Port of apps/daemon/src/agent-profile/service.test.ts
use super::*;
use orq_agent_profile_1::agent_profile::convert::ProfileConversion;
use orq_agent_profile_1::agent_profile::import::ProfileImportTake;
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_agent_profile_infra_1::agent_profile::testing::{FakeProfileAdapter, FakeProfileAdapterOptions, fake_item};
use orq_api_5::api_pkg::AgentProfileAgentId::*;
use orq_api_5::api_pkg::{HookDraft, MarkdownDocumentDraft, McpServerDraft, PluginInstallDraft, ProfileItem};
use rt::testing::temp_dir;
use rt::time::advance;
use std::collections::HashSet;
use std::future::Future;

type Agents = Rc<RefCell<Vec<AgentProfileAgentId>>>;
type Events = Rc<RefCell<Vec<AgentProfileChangedPayload>>>;

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Lines {
    fn has(&self, text: &str) -> bool {
        self.0.borrow().iter().any(|line| line.contains(text))
    }
}
impl Logger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
    fn error(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

struct Harness {
    service: Rc<AgentProfileService>,
    claude: Rc<FakeProfileAdapter>,
    codex: Rc<FakeProfileAdapter>,
    grok: Rc<FakeProfileAdapter>,
    opencode: Rc<FakeProfileAdapter>,
    installed: Rc<RefCell<HashSet<AgentProfileAgentId>>>,
    events: Events,
    warnings: Rc<Lines>,
}
impl Harness {
    fn new() -> Self {
        Self::with(|options| options)
    }
    fn with(overrides: impl FnOnce(AgentProfileServiceOptions) -> AgentProfileServiceOptions) -> Self {
        let [claude, codex, grok, opencode] = [Claude, Codex, Grok, Opencode].map(FakeProfileAdapter::new);
        let installed: Rc<RefCell<HashSet<_>>> = Rc::new(RefCell::new([Claude, Codex, Grok, Opencode].into()));
        let warnings = Rc::new(Lines::default());
        let adapters = [&claude, &codex, &grok, &opencode].map(|adapter| (adapter.agent, adapter.clone() as Rc<dyn ProfileAdapter>)).into();
        let asked = installed.clone();
        let agent_info = Rc::new(move |agent| {
            let installed = asked.borrow().contains(&agent);
            AgentInstallInfo { installed, version: installed.then(|| format!("{agent} 1.0")) }
        });
        let service = AgentProfileService::new(overrides(AgentProfileServiceOptions {
            homes: Some(resolve_agent_homes(&rt::Env::new(), Some("/home/daemon"))),
            logger: Some(warnings.clone()),
            now: Some(Rc::new(|| Date::parse("2026-09-28T12:00:00.000Z"))),
            ..AgentProfileServiceOptions::new(adapters, agent_info, same_item())
        }));
        let events = Events::default();
        let seen = events.clone();
        service.lifecycle.changed.on(move |payload| seen.borrow_mut().push(payload.clone()));
        Self { service, claude, codex, grok, opencode, installed, events, warnings }
    }
    fn uninstall(&self, agents: &[AgentProfileAgentId]) {
        self.installed.borrow_mut().retain(|agent| !agents.contains(agent));
    }
    /// Starts a call without awaiting it, as a TS call does.
    fn start<T: Clone + 'static, F: Future<Output = T> + 'static>(&self, call: impl FnOnce(Rc<AgentProfileService>) -> F) -> Promise<T> {
        rt::spawn(call(self.service.clone()))
    }
}

/// `(item) => ({ item, notes: [] })`.
fn same_item() -> ProfileConverter {
    Rc::new(|item, _, _| Ok(ProfileConversion { item: item.clone(), notes: Vec::new() }))
}

async fn rejects_with<T>(call: impl Future<Output = rt::Result<T>>, status: i64, code: AgentProfileErrorCode) {
    let Err(error) = call.await else { panic!("expected {code}") };
    let error = error.downcast_ref::<AgentProfileError>().unwrap_or_else(|| panic!("expected an AgentProfileError, got {error}"));
    assert_eq!((error.code, error.status), (code, status), "{}", error.message);
}

/// Lets every pending promise chain (fake realpaths, snapshot reads) run to completion.
async fn drain() {
    rt::promise::after_microtasks(50).await;
}

fn mcp_draft(name: &str) -> ProfileItemDraft {
    mcp_draft_over(name, McpTransport::Stdio)
}

fn mcp_draft_over(name: &str, transport: McpTransport) -> ProfileItemDraft {
    let stdio = transport == McpTransport::Stdio;
    let (command, url) = (stdio.then(|| "srv".into()), (!stdio).then(|| "https://x".into()));
    ProfileItemDraft::Mcp { mcp: McpServerDraft { name: name.into(), transport, command, url, ..Default::default() } }
}

fn document(name: &str) -> MarkdownDocumentDraft {
    MarkdownDocumentDraft { name: name.into(), ..Default::default() }
}

fn hook_draft() -> ProfileItemDraft {
    ProfileItemDraft::Hook { hook: HookDraft { event: "Stop".into(), command: "true".into(), ..Default::default() } }
}

fn ids(items: &[ProfileItem]) -> Vec<&str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

fn changed(agent: AgentProfileAgentId, revision: &str) -> AgentProfileChangedPayload {
    AgentProfileChangedPayload { agent, revision: revision.to_owned() }
}

async fn assert_gone(dir: &str) {
    assert_eq!(rt::fs::access(dir, rt::fs::constants::F_OK).await.unwrap_err().code(), Some("ENOENT"), "{dir} is gone");
}

use AgentProfileErrorCode as Code;
use ProfileConflictPolicy::{Fail, KeepBoth, Replace};
use ProfileItemKind::{Command, Hook, Mcp, Skill};

/// snapshot: a not-installed agent (or one with no adapter) answers an empty snapshot, not an error
#[rt::test]
async fn a_missing_agent_answers_an_empty_snapshot() {
    let h = Harness::new();
    h.uninstall(&[Grok]);
    let grok = h.service.snapshot(Grok).await.unwrap();
    assert!(!grok.installed);
    assert_eq!(grok.version, None);
    assert!(grok.items.is_empty());
    let expected = ProfileInstructionsInfo { path: "/home/daemon/.grok/AGENTS.md".into(), ..Default::default() };
    assert_eq!(grok.instructions, expected);
    assert!(h.grok.calls.borrow().is_empty(), "the adapter of a missing CLI is never asked");

    let installed = Rc::new(|_| AgentInstallInfo { installed: true, version: None });
    let options = AgentProfileServiceOptions::new(IndexMap::new(), installed, same_item());
    let partial = AgentProfileService::new(AgentProfileServiceOptions { logger: Some(Rc::new(Lines::default())), ..options });
    let claude = partial.snapshot(Claude).await.unwrap();
    assert!(!claude.installed);
    assert_eq!(claude.instructions.path, "");
}

/// overview: counts per kind per agent; one failing adapter reads as counts {} and is logged
#[rt::test]
async fn overview_counts() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Mcp, "a"), fake_item(Mcp, "b"), fake_item(Skill, "c")]);
    h.codex.fail_next("snapshot", rt::Error::new("codex config broke"));
    h.uninstall(&[Opencode]);
    let overview = h.service.overview().await;
    assert_eq!(
        rt::json::to_value(&overview.agents),
        json!([
            { "agent": "claude", "installed": true, "version": "claude 1.0", "counts": { "mcp": 2, "skill": 1 } },
            { "agent": "codex", "installed": true, "version": "codex 1.0", "counts": {} },
            { "agent": "grok", "installed": true, "version": "grok 1.0", "counts": {} },
            { "agent": "opencode", "installed": false, "counts": {} }
        ])
    );
    assert!(h.warnings.has("codex config broke"));
}

/// Not in the TS suite: the reads answer their keys in the order TS builds the objects in.
#[rt::test]
async fn reads_answer_their_keys_in_order() {
    let h = Harness::new();
    let root = temp_dir("orq-profile-files-");
    root.write("review/notes.md", "hi");
    let skill = ProfileItem { path: Some(root.join("review")), ..fake_item(Skill, "review") };
    h.claude.items.replace(vec![skill, fake_item(Mcp, "jira")]);
    h.uninstall(&[Codex, Grok, Opencode]);

    let overview = rt::json::stringify(&h.service.overview().await);
    let claude = r#"{"agents":[{"agent":"claude","installed":true,"counts":{"skill":1,"mcp":1},"version":"claude 1.0"},"#;
    assert!(overview.starts_with(claude), "{overview}");

    let files = rt::json::stringify(&h.service.item_files(Claude, "skill:review").await.unwrap());
    let sha = rt::crypto::sha256_hex("hi");
    let expected = format!(
        r#"{{"itemId":"skill:review","revision":"rev-review","files":[{{"path":"notes.md","size":2,"sha256":"{sha}","text":"hi"}}],"complete":true}}"#
    );
    assert_eq!(files, expected);

    h.installed.borrow_mut().insert(Grok);
    let copy = h.service.copy_preview(Claude, "skill:review", Grok, Fail, None).await.unwrap();
    let copy = rt::json::stringify(&copy);
    let head = r#"{"itemId":"skill:review","revision":"rev-review","kind":"skill","name":"review","notes":[],"tree":{"files":["#;
    assert!(copy.starts_with(head), "{copy}");
}

/// Not in the TS suite: only an item with files can be read, and a directory that is gone is a 4xx naming it.
#[rt::test]
async fn item_files_refusals() {
    let h = Harness::new();
    let gone = ProfileItem { path: Some("/nonexistent/orq-skill".into()), ..fake_item(Skill, "gone") };
    h.claude.items.replace(vec![gone, fake_item(Mcp, "jira")]);
    rejects_with(h.service.item_files(Claude, "skill:other"), 404, Code::ItemNotFound).await;
    let error = h.service.item_files(Claude, "mcp:jira").await.unwrap_err();
    assert_eq!(error.message(), "Only a skill's, a command's or an installed plugin's files can be read.");
    let error = h.service.item_files(Claude, "skill:gone").await.unwrap_err();
    let why = "ENOENT: no such file or directory, realpath '/nonexistent/orq-skill'";
    assert_eq!(error.message(), profile_errors::unreadable("/nonexistent/orq-skill", why).message);
}

/// mutations to one agent run one at a time, in order; a failure does not break the chain
#[rt::test]
async fn mutations_run_one_at_a_time() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Mcp, "a")]);
    let first_gate = h.claude.hold("create");
    h.claude.fail_next("setEnabled", profile_errors::conflict());

    let first = h.start(|service| async move { service.create(Claude, mcp_draft("one"), Fail).await });
    let second = h.start(|service| async move { service.set_enabled(Claude, "mcp:a", "rev-a", false).await });
    let third = h.start(|service| async move { service.remove(Claude, "mcp:a", "rev-a").await });

    // Another agent's queue is independent.
    h.service.create(Codex, mcp_draft("other"), Fail).await.unwrap();

    first_gate.resolve(());
    let one = first.await.unwrap();
    assert_eq!(one.item_ids, ["mcp:one"]);
    assert_eq!(ids(&one.snapshot.items), ["mcp:a", "mcp:one"]);
    rejects_with(second, 409, Code::ProfileConflict).await;
    let removed = third.await.unwrap();
    assert_eq!(removed.item_ids, ["mcp:a"]);
    assert_eq!(ids(&removed.snapshot.items), ["mcp:one"], "the answer is the snapshot read right after this write");
}

/// reads do not queue behind a held mutation
#[rt::test]
async fn reads_do_not_queue() {
    let h = Harness::new();
    let gate = h.claude.hold("create");
    let pending = h.start(|service| async move { service.create(Claude, mcp_draft("one"), Fail).await });
    let reading = h.start(|service| async move { service.snapshot(Claude).await });
    drain().await;
    assert!(reading.is_settled(), "the read settles while the mutation is still held");
    assert!(!pending.is_settled());
    assert!(reading.await.unwrap().items.is_empty());
    assert_eq!(h.service.read_instructions(Claude).await.unwrap().text, "");
    gate.resolve(());
    pending.await.unwrap();
}

/// a mutation or detail read on a not-installed agent is 404 AGENT_NOT_INSTALLED and never reaches the adapter
#[rt::test]
async fn a_not_installed_agent_is_404() {
    let h = Harness::new();
    h.uninstall(&[Codex]);
    let service = &h.service;
    rejects_with(service.create(Codex, mcp_draft("x"), Fail), 404, Code::AgentNotInstalled).await;
    rejects_with(service.set_enabled(Codex, "mcp:x", "r", true), 404, Code::AgentNotInstalled).await;
    rejects_with(service.read_item(Codex, "mcp:x"), 404, Code::AgentNotInstalled).await;
    rejects_with(service.read_instructions(Codex), 404, Code::AgentNotInstalled).await;
    rejects_with(service.copy(Claude, "skill:x", Codex, Fail), 404, Code::AgentNotInstalled).await;
    assert!(h.codex.calls.borrow().is_empty());
    assert!(h.claude.calls.borrow().is_empty(), "the source is not exported when the target cannot receive");
}

/// create: kinds the agent does not have or cannot create are 400 KIND_NOT_SUPPORTED
#[rt::test]
async fn create_refuses_unsupported_kinds() {
    let h = Harness::new();
    rejects_with(h.service.create(Opencode, hook_draft(), Fail), 400, Code::KindNotSupported).await;
    let command = ProfileItemDraft::Command { document: document("x") };
    rejects_with(h.service.create(Codex, command, Fail), 400, Code::KindNotSupported).await;
    assert!(h.opencode.calls.borrow().is_empty());
    assert!(h.codex.calls.borrow().is_empty());
}

/// create/update: names follow the shared rules and MCP transports the agent's own
#[rt::test]
async fn names_and_transports_are_checked() {
    let h = Harness::new();
    let service = &h.service;
    rejects_with(service.create(Claude, mcp_draft("bad name"), Fail), 400, Code::InvalidName).await;
    rejects_with(service.create(Claude, mcp_draft("ends_"), Fail), 400, Code::InvalidName).await;
    let skill = ProfileItemDraft::Skill { document: document("Bad_Skill") };
    rejects_with(service.create(Claude, skill, Fail), 400, Code::InvalidName).await;
    let command = |name: &str| ProfileItemDraft::Command { document: document(name) };
    rejects_with(service.create(Claude, command("a/b/c"), Fail), 400, Code::InvalidName).await;
    rejects_with(service.create(Codex, mcp_draft_over("remote", McpTransport::Sse), Fail), 400, Code::InvalidItem).await;
    h.claude.items.replace(vec![fake_item(Mcp, "jira")]);
    rejects_with(service.update(Claude, "mcp:jira", "rev-jira", mcp_draft("no way")), 400, Code::InvalidName).await;
    assert!(h.claude.calls.borrow().is_empty());
    assert!(h.codex.calls.borrow().is_empty());
    // A valid one goes through.
    assert_eq!(service.create(Claude, command("git/pr"), Fail).await.unwrap().item_ids, ["command:git/pr"]);
}

/// update: plugins and marketplaces are not editable; the draft kind must match the item
#[rt::test]
async fn update_refuses_plugins_and_other_kinds() {
    let h = Harness::new();
    let plugin = PluginInstallDraft::Marketplace { plugin: "p".into(), marketplace: "m".into() };
    rejects_with(h.service.update(Claude, "plugin:p@m", "r", ProfileItemDraft::Plugin { plugin }), 400, Code::KindNotSupported).await;
    rejects_with(h.service.update(Claude, "skill:x", "r", mcp_draft("x")), 400, Code::InvalidRequest).await;
    rejects_with(h.service.update(Opencode, "hook:Stop:abc", "r", hook_draft()), 400, Code::KindNotSupported).await;
    assert!(h.claude.calls.borrow().is_empty());
}

/// trust, legacy migration and marketplace plugins answer KIND_NOT_SUPPORTED where the adapter has none
#[rt::test]
async fn optional_methods_an_adapter_lacks() {
    let h = Harness::new();
    rejects_with(h.service.trust(Claude, "hook:Stop:abc", "r"), 400, Code::KindNotSupported).await;
    rejects_with(h.service.migrate_legacy_instructions(Grok, ""), 400, Code::KindNotSupported).await;
    rejects_with(h.service.list_marketplace_plugins(Opencode, "m"), 400, Code::KindNotSupported).await;
}

/// a mutation emits changed once with the fresh revision; a no-op write and plain reads emit nothing
#[rt::test]
async fn changed_is_emitted_once_per_revision() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Mcp, "a"), fake_item(Skill, "b")]);
    let before = h.service.snapshot(Claude).await.unwrap();
    let response = h.service.set_enabled(Claude, "mcp:a", "rev-a", false).await.unwrap();
    assert_ne!(response.snapshot.revision, before.revision);
    assert_eq!(*h.events.borrow(), [changed(Claude, &response.snapshot.revision)]);

    // Reordering the same items and turning it off again changes nothing: no event.
    h.claude.items.borrow_mut().reverse();
    h.service.set_enabled(Claude, "mcp:a", "rev-a", false).await.unwrap();
    h.service.snapshot(Claude).await.unwrap();
    assert_eq!(h.events.borrow().len(), 1);

    // A change made outside Orquester and noticed by a read is announced (clients holding the old revision refetch).
    h.claude.items.borrow_mut().push(fake_item(Skill, "outside"));
    let after = h.service.snapshot(Claude).await.unwrap();
    assert_eq!(h.events.borrow().last(), Some(&changed(Claude, &after.revision)));
    assert_eq!(h.events.borrow().len(), 2);
}

/// the first mutation on an agent is announced even with no baseline
#[rt::test]
async fn the_first_mutation_is_announced() {
    let h = Harness::new();
    let response = h.service.create(Grok, mcp_draft("x"), Fail).await.unwrap();
    assert_eq!(*h.events.borrow(), [changed(Grok, &response.snapshot.revision)]);
}

/// a revision from a read that began before a newer one is dropped, never announced
#[rt::test]
async fn an_older_read_is_never_announced() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Mcp, "a")]);
    h.service.snapshot(Claude).await.unwrap(); // baseline
    let gate = h.claude.hold("snapshot");
    let slow = h.start(|service| async move { service.snapshot(Claude).await }); // starts first, sees the old state… once released
    drain().await;
    h.claude.items.replace(vec![fake_item(Mcp, "b")]);
    let fast = h.service.snapshot(Claude).await.unwrap();
    assert_eq!(*h.events.borrow(), [changed(Claude, &fast.revision)]);
    h.claude.items.replace(vec![fake_item(Mcp, "a")]); // what the slow read will see
    gate.resolve(());
    slow.await.unwrap();
    assert_eq!(h.events.borrow().len(), 1, "the slow read's older revision is not announced");
}

/// publishAgentProfileEvents puts every change on the agent-profile channel
#[rt::test]
async fn events_are_published() {
    #[derive(Default)]
    struct Published(RefCell<Vec<Value>>);
    impl EventPublisher for Published {
        fn publish(&self, channel: &str, r#type: &str, payload: Value) {
            self.0.borrow_mut().push(json!({ "channel": channel, "type": r#type, "payload": payload }));
        }
    }
    let h = Harness::new();
    let published = Rc::new(Published::default());
    publish_agent_profile_events(&h.service, published.clone());
    let response = h.service.create(Claude, mcp_draft("x"), Fail).await.unwrap();
    let payload = json!({ "agent": "claude", "revision": response.snapshot.revision });
    assert_eq!(*published.0.borrow(), [json!({ "channel": "agent-profile", "type": "agentProfile.changed", "payload": payload })]);
}

/// afterWrite runs after each successful write only, and its failures never fail the write
#[rt::test]
async fn after_write_runs_after_successful_writes() {
    let seen = Agents::default();
    // Where TS throws or rejects, the hook's future fails.
    let failure: Rc<Cell<Option<&'static str>>> = Rc::default();
    let (calls, fails) = (seen.clone(), failure.clone());
    let after_write = Rc::new(move |agent| -> LocalBoxFuture<'static, _> {
        calls.borrow_mut().push(agent);
        let result = fails.get().map_or(Ok(()), |message| Err(rt::Error::new(message)));
        Box::pin(async move { result })
    });
    let h = Harness::with(|options| AgentProfileServiceOptions { after_write: Some(after_write), ..options });
    h.service.create(Opencode, mcp_draft("a"), Fail).await.unwrap();
    assert_eq!(*seen.borrow(), [Opencode]);

    h.opencode.fail_next("create", profile_errors::exists("b"));
    rejects_with(h.service.create(Opencode, mcp_draft("b"), Fail), 409, Code::ItemExists).await;
    assert_eq!(*seen.borrow(), [Opencode], "not after a failed write");

    failure.set(Some("recycle threw"));
    h.service.create(Opencode, mcp_draft("c"), Fail).await.unwrap();
    failure.set(Some("recycle rejected"));
    h.service.create(Opencode, mcp_draft("d"), Fail).await.unwrap();
    drain().await;
    assert_eq!(*seen.borrow(), [Opencode, Opencode, Opencode]);
    assert!(h.warnings.has("recycle threw"));
    assert!(h.warnings.has("recycle rejected"));
}

/// Imports whose picks are commands of those names; the import `gone` does not exist.
#[derive(Default)]
struct CommandImports {
    released: Rc<RefCell<Vec<String>>>,
}
#[async_trait(?Send)]
impl ProfileImports for CommandImports {
    async fn scan_git(&self, _agent: AgentProfileAgentId, _url: &str) -> rt::Result<ProfileImportScanResponse> {
        panic!("not scanned")
    }
    async fn scan_upload(&self, _agent: AgentProfileAgentId, _name: &str, _file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        panic!("not scanned")
    }
    async fn take(&self, _agent: AgentProfileAgentId, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake> {
        if import_id == "gone" {
            return Err(profile_errors::import_not_found(import_id).into());
        }
        let command = |name: &String| PortableItem::Command { name: name.clone(), frontmatter: Default::default(), body: String::new() };
        let (released, import_id) = (self.released.clone(), import_id.to_owned());
        let release = Rc::new(move || -> LocalBoxFuture<'static, ()> {
            let (released, import_id) = (released.clone(), import_id.clone());
            Box::pin(async move { released.borrow_mut().push(import_id) })
        });
        let notes = picks.iter().map(|name| format!("{name}: converted")).collect();
        Ok(ProfileImportTake::new(picks.iter().map(command).collect(), notes, release))
    }
}

fn picks(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// a mutation that fails after writing part of its work still announces the change and runs afterWrite
#[rt::test]
async fn a_partial_write_is_announced() {
    let seen = Agents::default();
    let calls = seen.clone();
    let after_write = Rc::new(move |agent| -> LocalBoxFuture<'static, _> {
        calls.borrow_mut().push(agent);
        Box::pin(async { Ok(()) })
    });
    let h = Harness::with(|options| AgentProfileServiceOptions {
        imports: Some(Rc::new(CommandImports::default())),
        after_write: Some(after_write),
        ..options
    });
    h.opencode.items.replace(vec![fake_item(Command, "two")]);
    let baseline = h.service.snapshot(Opencode).await.unwrap();

    // "one" lands, then "two" collides: the import fails with the first item already written.
    rejects_with(h.service.create_from_import(Opencode, "imp", &picks(&["one", "two"]), Fail), 409, Code::ItemExists).await;
    assert_eq!(ids(&h.opencode.items.borrow()), ["command:two", "command:one"]);
    let after = h.service.snapshot(Opencode).await.unwrap();
    assert_ne!(after.revision, baseline.revision);
    assert_eq!(*h.events.borrow(), [changed(Opencode, &after.revision)], "the partial write is announced");
    assert_eq!(*seen.borrow(), [Opencode], "OpenCode servers are recycled for the partial write");

    // A failure that wrote nothing announces nothing and recycles nothing.
    rejects_with(h.service.create_from_import(Opencode, "imp", &picks(&["two"]), Fail), 409, Code::ItemExists).await;
    assert_eq!(h.events.borrow().len(), 1);
    assert_eq!(*seen.borrow(), [Opencode]);
}

/// copy: exports from the source, imports into the target, answers the TARGET's snapshot and removes the temp dir
#[rt::test]
async fn copy_answers_the_target_and_cleans_up() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Skill, "review")]);
    let response = h.service.copy(Claude, "skill:review", Grok, KeepBoth).await.unwrap();
    assert_eq!(response.snapshot.agent, Grok);
    assert_eq!(response.item_ids, ["skill:review"]);
    let dir = h.claude.exported_dirs.borrow()[0].clone();
    assert_gone(&dir).await;
    assert_eq!(h.events.borrow().iter().map(|event| event.agent).collect::<Vec<_>>(), [Grok]);
}

/// copy: the temp dir is removed when the import fails too
#[rt::test]
async fn a_failed_copy_cleans_up() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Skill, "review")]);
    h.codex.fail_next("importItem", profile_errors::exists("review"));
    rejects_with(h.service.copy(Claude, "skill:review", Codex, Fail), 409, Code::ItemExists).await;
    let dir = h.claude.exported_dirs.borrow()[0].clone();
    assert_gone(&dir).await;
}

/// copy: refused onto the same agent, for non-copyable kinds, and where the target cannot create the kind
#[rt::test]
async fn copy_refusals() {
    let h = Harness::new();
    let hook = ProfileItem { id: "hook:Stop:abc".into(), ..fake_item(Hook, "x") };
    h.claude.items.replace(vec![fake_item(Command, "deploy"), hook]);
    rejects_with(h.service.copy(Claude, "command:deploy", Claude, Fail), 400, Code::InvalidRequest).await;
    rejects_with(h.service.copy(Claude, "hook:Stop:abc", Grok, Fail), 400, Code::KindNotSupported).await;
    assert!(h.claude.calls.borrow().is_empty(), "refused before any export");
    // A converter must produce a kind that the target can create.
    rejects_with(h.service.copy(Claude, "command:deploy", Codex, Fail), 400, Code::KindNotSupported).await;
    assert!(h.codex.calls.borrow().is_empty());
}

/// copy with a converter: imports the converted item and removes its temp dir
#[rt::test]
async fn copy_with_a_converter() {
    let converted = temp_dir("orq-profile-converted-");
    let dir = converted.path().to_owned();
    let converter: ProfileConverter = Rc::new(move |_, _, _| {
        Ok(ProfileConversion { item: PortableItem::Skill { name: "deploy".into(), dir: dir.clone() }, notes: Vec::new() })
    });
    let h = Harness::with(|options| AgentProfileServiceOptions { converter, ..options });
    h.claude.items.replace(vec![fake_item(Command, "deploy")]);
    let response = h.service.copy(Claude, "command:deploy", Codex, Fail).await.unwrap();
    assert_eq!(response.item_ids, ["skill:deploy"]);
    assert_gone(converted.path()).await;
}

/// copy: opposite copies between two agents do not deadlock
#[rt::test]
async fn opposite_copies_do_not_deadlock() {
    let h = Harness::new();
    h.claude.items.replace(vec![fake_item(Command, "a")]);
    h.grok.items.replace(vec![fake_item(Command, "b")]);
    let one = h.start(|service| async move { service.copy(Claude, "command:a", Grok, Fail).await });
    let two = h.start(|service| async move { service.copy(Grok, "command:b", Claude, Fail).await });
    assert_eq!(one.await.unwrap().item_ids, ["command:a"]);
    assert_eq!(two.await.unwrap().item_ids, ["command:b"]);
}

/// imports: take → importItem for each pick in the agent's queue → release, whatever happens
#[rt::test]
async fn imports_are_taken_written_and_released() {
    let imports = Rc::new(CommandImports::default());
    let released = imports.released.clone();
    let h = Harness::with(|options| AgentProfileServiceOptions { imports: Some(imports), ..options });
    let service = &h.service;

    let response = service.create_from_import(Grok, "imp-1", &picks(&["one", "two"]), Replace).await.unwrap();
    assert_eq!(response.item_ids, ["command:one", "command:two"]);
    assert_eq!(response.notes, ["one: converted", "two: converted"], "what the conversion changed is reported");
    assert_eq!(*released.borrow(), ["imp-1"]);

    // A pick the agent cannot receive refuses the whole import before anything is written.
    rejects_with(service.create_from_import(Grok, "imp-2", &picks(&["ok", "Not Valid"]), Fail), 400, Code::InvalidName).await;
    assert_eq!(*released.borrow(), ["imp-1", "imp-2"]);
    assert_eq!(h.grok.imported.borrow().len(), 2);
    // Codex cannot create commands.
    rejects_with(service.create_from_import(Codex, "imp-3", &picks(&["x"]), Fail), 400, Code::KindNotSupported).await;
    assert_eq!(*released.borrow(), ["imp-1", "imp-2", "imp-3"]);
    rejects_with(service.create_from_import(Grok, "gone", &picks(&["x"]), Fail), 404, Code::ImportNotFound).await;
    rejects_with(service.create_from_import(Grok, "empty", &[], Fail), 400, Code::ImportFailed).await;
}

// --- Change detection ---

struct FakeWatch {
    path: String,
    closed: Cell<bool>,
    on_change: Rc<dyn Fn()>,
    on_error: Rc<dyn Fn(&rt::Error)>,
}
impl FakeWatch {
    fn change(&self) {
        if !self.closed.get() {
            (self.on_change)();
        }
    }
    fn fail(&self, error: rt::Error) {
        if !self.closed.get() {
            (self.on_error)(&error);
        }
    }
}
impl ProfileWatchHandle for FakeWatch {
    fn close(&self) {
        self.closed.set(true);
    }
}

/// `fakeWatching(existing)`: every other path is ENOENT.
#[derive(Clone)]
struct FakeWatching {
    existing: Rc<[&'static str]>,
    watches: Rc<RefCell<Vec<Rc<FakeWatch>>>>,
}
impl FakeWatching {
    fn new(existing: &[&'static str]) -> Self {
        Self { existing: existing.into(), watches: Rc::default() }
    }
    fn real(&self, path: &str) -> rt::Result<String> {
        if self.existing.contains(&path) {
            return Ok(format!("/real{path}"));
        }
        Err(rt::Error::new(format!("ENOENT: {path}")).with_code("ENOENT"))
    }
    fn realpath(&self) -> Rc<dyn Fn(String) -> LocalBoxFuture<'static, rt::Result<String>>> {
        let me = self.clone();
        Rc::new(move |path| {
            let real = me.real(&path);
            Box::pin(async move { real })
        })
    }
    fn open(&self, path: &str, on_change: Rc<dyn Fn()>, on_error: Rc<dyn Fn(&rt::Error)>) -> Rc<dyn ProfileWatchHandle> {
        let watch = Rc::new(FakeWatch { path: path.to_owned(), closed: Cell::new(false), on_change, on_error });
        self.watches.borrow_mut().push(watch.clone());
        watch
    }
    fn watch(&self) -> ProfileWatchFn {
        let me = self.clone();
        Rc::new(move |path, on_change, on_error| Ok(me.open(path, on_change, on_error)))
    }
    fn harness(&self) -> Harness {
        Harness::with(|options| AgentProfileServiceOptions { watch: Some(self.watch()), realpath: Some(self.realpath()), ..options })
    }
    fn open_watches(&self) -> Vec<Rc<FakeWatch>> {
        self.watches.borrow().iter().filter(|watch| !watch.closed.get()).cloned().collect()
    }
    fn live(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.open_watches().iter().map(|watch| watch.path.clone()).collect();
        paths.sort();
        paths
    }
}

const CLAUDE_CONFIG: &str = "/fake/claude/config";
const REAL_CLAUDE_CONFIG: &str = "/real/fake/claude/config";
const NONE: [&str; 0] = [];

/// watching: changes are debounced for 500 ms and unchanged snapshots are not announced
#[rt::test(paused)]
async fn watching_is_debounced() {
    let fake = FakeWatching::new(&[CLAUDE_CONFIG, "/fake/codex/config"]);
    let h = fake.harness();
    h.uninstall(&[Grok, Opencode]);
    let files_changed = Agents::default();
    let seen = files_changed.clone();
    h.service.lifecycle.files_changed.on(move |agent| seen.borrow_mut().push(*agent));

    h.service.start();
    drain().await;

    let claude_watch = || fake.open_watches().into_iter().find(|watch| watch.path == REAL_CLAUDE_CONFIG).unwrap();
    // A burst of events → one re-read, 500 ms after the last one.
    claude_watch().change();
    advance(300).await;
    claude_watch().change();
    advance(499).await;
    drain().await;
    assert_eq!(h.events.borrow().len(), 0, "still inside the debounce window");
    h.claude.items.replace(vec![fake_item(Mcp, "edited-by-hand")]);
    let read = h.claude.next_snapshot();
    advance(1).await;
    read.await;
    drain().await;
    assert_eq!(h.events.borrow().len(), 1, "a watcher-seen change is announced even with no baseline");
    assert_eq!(h.events.borrow()[0].agent, Claude);

    // An event that changed nothing: re-read, no announcement.
    claude_watch().change();
    let again = h.claude.next_snapshot();
    advance(500).await;
    again.await;
    drain().await;
    assert_eq!(h.events.borrow().len(), 1);
    // `files_changed` follows every debounced check, moved or not (runtime settings are not in the snapshot).
    assert_eq!(*files_changed.borrow(), [Claude, Claude]);

    h.service.stop().await;
}

/// watching: an error closes the agent's watchers; the next snapshot re-arms them
#[rt::test(paused)]
async fn a_watch_error_is_re_armed_by_a_read() {
    let fake = FakeWatching::new(&[CLAUDE_CONFIG]);
    let h = fake.harness();
    h.uninstall(&[Codex, Grok, Opencode]);

    h.service.start();
    drain().await;
    assert_eq!(fake.live(), [REAL_CLAUDE_CONFIG]);
    let first = fake.watches.borrow()[0].clone();
    first.fail(rt::Error::new("EMFILE"));
    assert_eq!(fake.live(), NONE);
    assert!(h.warnings.has("EMFILE"));

    h.service.snapshot(Claude).await.unwrap();
    drain().await;
    assert_eq!(fake.live(), [REAL_CLAUDE_CONFIG]);
    recovers(&h, &fake).await;
}

/// The re-armed watch works: a change through it is announced.
async fn recovers(h: &Harness, fake: &FakeWatching) {
    h.claude.items.replace(vec![fake_item(Mcp, "recovered")]);
    let read = h.claude.next_snapshot();
    fake.open_watches()[0].change();
    advance(500).await;
    read.await;
    drain().await;
    assert_eq!(h.events.borrow().iter().map(|event| event.agent).collect::<Vec<_>>(), [Claude]);
    h.service.stop().await;
}

/// watching: a watch that throws while arming leaves the agent unarmed (retried on the next read)
#[rt::test(paused)]
async fn a_failed_arm_is_retried_by_a_read() {
    let fake = FakeWatching::new(&[CLAUDE_CONFIG]);
    let (opened, failures) = (fake.clone(), Cell::new(1));
    let watch: ProfileWatchFn = Rc::new(move |path, on_change, on_error| {
        if failures.replace(0) > 0 {
            return Err(rt::Error::new("ENOSPC"));
        }
        Ok(opened.open(path, on_change, on_error))
    });
    let h = Harness::with(|options| AgentProfileServiceOptions { watch: Some(watch), realpath: Some(fake.realpath()), ..options });
    h.uninstall(&[Codex, Grok, Opencode]);
    h.service.start();
    drain().await;
    assert_eq!(fake.live(), NONE);
    h.service.snapshot(Claude).await.unwrap();
    drain().await;
    assert_eq!(fake.live(), [REAL_CLAUDE_CONFIG], "a read retries the failed arm");
    recovers(&h, &fake).await;
}

/// stop: closes every watcher and pending timer, closes the adapters, and nothing runs afterwards
#[rt::test(paused)]
async fn stop_closes_everything() {
    let fake = FakeWatching::new(&[CLAUDE_CONFIG, "/fake/codex/config", "/fake/grok/config", "/fake/opencode/config"]);
    let h = fake.harness();
    h.service.start();
    drain().await;
    assert_eq!(fake.live().len(), 4);
    fake.open_watches()[0].change(); // a debounce timer is pending
    h.service.stop().await;
    assert_eq!(fake.live(), NONE);
    for adapter in [&h.claude, &h.codex, &h.grok, &h.opencode] {
        assert_eq!(adapter.closed.get(), 1);
    }
    advance(1000).await;
    drain().await;
    assert_eq!(h.events.borrow().len(), 0);
    // A read after stop does not re-arm.
    h.service.snapshot(Claude).await.unwrap();
    drain().await;
    assert_eq!(fake.live(), NONE);
    // start() after stop() is a no-op.
    h.service.start();
    drain().await;
    assert_eq!(fake.live(), NONE);
    h.service.stop().await; // idempotent
    assert_eq!(h.claude.closed.get(), 1);
}

/// stop during arming closes the watchers that arming opens
#[rt::test(paused)]
async fn stop_during_arming() {
    let fake = FakeWatching::new(&[CLAUDE_CONFIG]);
    let gate: Deferred<()> = Deferred::new();
    let (held, resolved) = (gate.clone(), fake.realpath());
    let realpath = Rc::new(move |path| -> LocalBoxFuture<'static, _> {
        let (held, resolved) = (held.promise(), resolved.clone());
        Box::pin(async move {
            held.await;
            resolved(path).await
        })
    });
    let h = Harness::with(|options| AgentProfileServiceOptions { watch: Some(fake.watch()), realpath: Some(realpath), ..options });
    h.uninstall(&[Codex, Grok, Opencode]);
    h.service.start();
    h.service.stop().await;
    gate.resolve(());
    drain().await;
    assert_eq!(fake.live(), NONE);
}

/// the default watcher: a real fs.watch on the nearest existing directory announces a file created in it
#[rt::test]
async fn the_default_watcher() {
    let root = temp_dir("orq-profile-watch-");
    let dir = rt::fs::realpath(root.path()).await.unwrap();
    let settings = path::join(&[&dir, "settings.json"]);
    let adapter = FakeProfileAdapter::with_options(Claude, FakeProfileAdapterOptions { paths: Some(vec![settings.clone()]) });
    let resolved_paths: Rc<RefCell<Vec<String>>> = Rc::default();
    let resolved_once: Deferred<()> = Deferred::new();
    let (resolved, armed) = (resolved_paths.clone(), resolved_once.clone());
    let installed = Rc::new(|_| AgentInstallInfo { installed: true, version: None });
    let adapters = [(Claude, adapter.clone() as Rc<dyn ProfileAdapter>)].into();
    let service = AgentProfileService::new(AgentProfileServiceOptions {
        logger: Some(Rc::new(Lines::default())),
        debounce_ms: Some(0),
        // The real realpath, observed: once it answered, the real watch is opened right after.
        realpath: Some(Rc::new(move |path| {
            let (resolved, armed) = (resolved.clone(), armed.clone());
            Box::pin(async move {
                let real = rt::fs::realpath(&path).await?;
                resolved.borrow_mut().push(real.clone());
                armed.resolve(());
                Ok(real)
            })
        })),
        ..AgentProfileServiceOptions::new(adapters, installed, same_item())
    });
    service.start();
    resolved_once.promise().await;
    drain().await;
    assert_eq!(*resolved_paths.borrow(), [dir], "settings.json does not exist yet: its directory is watched");
    adapter.items.replace(vec![fake_item(Mcp, "written")]);
    let changed: Deferred<AgentProfileChangedPayload> = Deferred::new();
    let announced = changed.clone();
    service.lifecycle.changed.once(move |payload| {
        announced.resolve(payload.clone());
    });
    rt::fs::write_file(&settings, "{}").await.unwrap();
    assert_eq!(changed.promise().await.agent, Claude);
    service.stop().await;
    assert_eq!(adapter.closed.get(), 1);
}
