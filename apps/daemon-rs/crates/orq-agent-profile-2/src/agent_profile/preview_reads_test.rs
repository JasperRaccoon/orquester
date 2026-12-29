//! Port of apps/daemon/src/agent-profile/preview-reads.test.ts
//!
//! The approval-card reads through the service, the adapters and the routes: what a plugin ships and its source inside its marketplace, an
//! item's files, previews of a copy and of an import. The tests of the reads alone are beside their module, in `orq-agent-profile-1`.
use super::*;
use crate::agent_profile::routes::{AgentProfilePreviewReads, AgentProfileRouteDeps, register_agent_profile_routes};
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_agent_profile_1::agent_profile::convert::ProfileConversion;
use orq_agent_profile_1::agent_profile::import::{ProfileImportStore, ProfileImportStoreOptions};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::plugins::{ClaudePluginSource, claude_plugin_fetch, claude_plugin_source};
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::codex_config_client::CodexPluginSummary;
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::{codex_marketplace_root, codex_plugin_location};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PluginFetchSource, PortableMcpServer, ProfileLogger};
use orq_agent_profile_infra_1::agent_profile::testing::{FakeProfileAdapter, fake_item};
use orq_api_5::api_pkg::{AgentProfileAgentId::*, DaemonMcpReplaced, ProfileImportSource, ProfileItem};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use rt::uri::encode_uri_component as enc;

fn paths(files: &[ProfilePreviewFile]) -> Vec<&str> {
    files.iter().map(|file| file.path.as_str()).collect()
}

fn text_of<'f>(files: &'f [ProfilePreviewFile], path: &str) -> &'f str {
    files.iter().find(|file| file.path == path).unwrap().text.as_deref().unwrap()
}

fn link(target: &str, path: &str) {
    sync::mkdir(&path::dirname(path), rt::fs::MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(target, path).unwrap();
}

fn root() -> TempDir {
    temp_dir("orq-preview-reads-")
}

fn put(root: &TempDir, path: &str, value: Value) {
    root.write(path, rt::json::stringify(&value));
}

fn url_only(url: &str) -> PluginFetchSource {
    PluginFetchSource { url: url.to_owned(), ref_: None, path: None, catalog_plugin: None }
}

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}
impl Logger for Quiet {}

/// pluginProvidesOf and claudePluginSource: what a plugin ships, and where it lives in its marketplace
#[rt::test]
async fn plugin_provides_and_claude_source() {
    let root = root();
    let catalog = json!({
        "metadata": { "pluginRoot": "./plugins" },
        "plugins": [
            { "name": "deploy", "source": "./plugins/deploy", "version": "1.2.0" },
            { "name": "bare", "source": "bare" },
            { "name": "far", "source": { "source": "github", "repo": "acme/far" } },
            { "name": "escape", "source": "../../etc" }
        ]
    });
    put(&root, "market/.claude-plugin/marketplace.json", catalog);
    let inline = json!({ "url": "https://x.example/mcp", "headers": { "Authorization": "secret" } });
    let manifest = json!({ "name": "deploy", "mcpServers": { "inline": inline } });
    put(&root, "market/plugins/deploy/.claude-plugin/plugin.json", manifest);
    root.write("market/plugins/deploy/skills/ship/SKILL.md", "ship");
    root.write("market/plugins/deploy/commands/git/pr.md", "pr");
    root.write("market/plugins/deploy/agents/reviewer.md", "reviewer");
    let handlers = json!([{ "type": "command", "command": "./hooks/post.sh" }]);
    let hooks = json!({ "hooks": { "PostToolUse": [{ "matcher": "Bash", "hooks": handlers }] } });
    put(&root, "market/plugins/deploy/hooks/hooks.json", hooks);
    let deployer = json!({ "command": "node", "args": ["server.js"], "env": { "TOKEN": "t0ken" } });
    put(&root, "market/plugins/deploy/.mcp.json", json!({ "mcpServers": { "deployer": deployer } }));
    let (market, plugin) = (root.join("market"), root.join("market/plugins/deploy"));
    let provides = rt::json::to_value(&plugin_provides_of(&read_preview_tree(&plugin).await.unwrap(), None));
    assert_eq!(
        provides,
        json!({
            "skills": ["ship"], "commands": ["git/pr"], "agents": ["reviewer"],
            "hooks": [{ "event": "PostToolUse", "matcher": "Bash", "command": "./hooks/post.sh" }],
            "mcpServers": [
                { "name": "deployer", "command": "node", "args": ["server.js"], "envKeys": ["TOKEN"], "headerKeys": [] },
                { "name": "inline", "url": "https://x.example/mcp", "envKeys": [], "headerKeys": ["Authorization"] }
            ]
        })
    );
    assert!(!rt::json::stringify(&provides).contains("t0ken"), "env values are never part of what a plugin provides");
    let source = |plugin: &'static str| claude_plugin_source(&market, plugin, None);
    let deploy = ClaudePluginSource { version: Some("1.2.0".into()), entry: None, source: PluginSource::Local { dir: plugin } };
    assert_eq!(source("deploy").await.unwrap(), deploy);
    let bare = PluginSource::Local { dir: root.join("market/plugins/bare") };
    assert_eq!(source("bare").await.unwrap(), ClaudePluginSource { version: None, entry: None, source: bare });
    let far = PluginSource::Remote { description: "github acme/far".into(), fetch: Some(url_only("https://github.com/acme/far.git")) };
    assert_eq!(source("far").await.unwrap(), ClaudePluginSource { version: None, entry: None, source: far });
    assert!(source("escape").await.unwrap_err().message().contains("outside the marketplace"));
    assert!(source("ghost").await.unwrap_err().message().contains("does not list"));
}

/// A store whose clone writes `files`, and which already has `existing`.
fn store(root: &TempDir, existing: &'static [&'static str], files: &'static [(&'static str, &'static str)]) -> Rc<ProfileImportStore> {
    let existing = Rc::new(move |_| -> LocalBoxFuture<'static, _> { Box::pin(async move { Ok(existing.iter().map(|&key| key.to_owned()).collect()) }) });
    ProfileImportStore::new(ProfileImportStoreOptions {
        clone: Some(Rc::new(move |_, _, dest, _| {
            Box::pin(async move {
                for (path, text) in files {
                    let path = path::join(&[&dest, path]);
                    rt::fs::mkdir(&path::dirname(&path), rt::fs::MkdirOptions::RECURSIVE).await?;
                    rt::fs::write_file(&path, text).await?;
                }
                Ok(())
            })
        })),
        ..ProfileImportStoreOptions::new(root.join("imports"), existing, Rc::new(Quiet))
    })
}

/// The recorded preview reads: each call is `[method, ...args]`, an absent argument `null`.
#[derive(Default)]
struct Previews(RefCell<Vec<Value>>);
impl Previews {
    fn calls(&self) -> Vec<Value> {
        self.0.take()
    }
}
#[async_trait(?Send)]
impl AgentProfilePreviewReads for Previews {
    async fn item_files(&self, agent: AgentProfileAgentId, id: &str) -> rt::Result<ProfileItemFilesResponse> {
        self.0.borrow_mut().push(json!(["itemFiles", agent, id]));
        let tree = ProfilePreviewTree { files: Vec::new(), complete: true };
        Ok(ProfileItemFilesResponse { tree, item_id: "skill:a".into(), revision: "r".into(), ..Default::default() })
    }
    async fn import_detail(
        &self,
        agent: AgentProfileAgentId,
        import_id: &str,
        on_conflict: ProfileConflictPolicy,
        order: ImportDetailOrder,
    ) -> rt::Result<ProfileImportDetailResponse> {
        self.0.borrow_mut().push(json!(["importDetail", agent, import_id, on_conflict, order.picks, order.taken]));
        let source = ProfileImportSource::Upload { name: "x.zip".into() };
        Ok(ProfileImportDetailResponse { import_id: "i".into(), source, candidates: Vec::new() })
    }
    async fn plugin_preview(&self, agent: AgentProfileAgentId, marketplace: &str, plugin: &str) -> rt::Result<ProfilePluginPreviewResponse> {
        self.0.borrow_mut().push(json!(["pluginPreview", agent, marketplace, plugin]));
        let source = ProfilePluginPreviewSource::Unavailable { reason: "r".into() };
        Ok(ProfilePluginPreviewResponse { marketplace: "m".into(), plugin: "p".into(), source, ..Default::default() })
    }
    async fn keep_both_name(
        &self,
        agent: AgentProfileAgentId,
        kind: ProfileCopyableKind,
        name: &str,
        also_taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<String> {
        self.0.borrow_mut().push(json!(["keepBothName", agent, kind, name, also_taken]));
        Ok("x-2".into())
    }
    async fn copy_preview(
        &self,
        from_agent: AgentProfileAgentId,
        id: &str,
        to_agent: AgentProfileAgentId,
        on_conflict: ProfileConflictPolicy,
        taken: Option<&ProfileTakenNames>,
    ) -> rt::Result<ProfileCopyPreviewResponse> {
        self.0.borrow_mut().push(json!(["copyPreview", from_agent, id, to_agent, on_conflict, taken]));
        let kind = ProfileCopyableKind::Skill;
        Ok(ProfileCopyPreviewResponse { item_id: "skill:a".into(), revision: "r".into(), kind, name: "a".into(), ..Default::default() })
    }
}

/// The options of a service over `adapters`, whose converter answers the item with `notes`.
fn options(adapters: impl IntoIterator<Item = Rc<FakeProfileAdapter>>, notes: &'static [&'static str]) -> AgentProfileServiceOptions {
    let adapters = adapters.into_iter().map(|adapter| (adapter.agent, adapter as Rc<dyn ProfileAdapter>)).collect();
    let converter: ProfileConverter =
        Rc::new(move |item, _, _| Ok(ProfileConversion { item: item.clone(), notes: notes.iter().map(|&note| note.to_owned()).collect() }));
    let installed = Rc::new(|_| AgentInstallInfo { installed: true, version: None });
    AgentProfileServiceOptions { logger: Some(Rc::new(Quiet)), ..AgentProfileServiceOptions::new(adapters, installed, converter) }
}

/// routes: the card reads answer what the service reads
#[rt::test]
async fn card_read_routes() {
    let previews = Rc::new(Previews::default());
    let service = AgentProfileService::new(options([], &[]));
    let app = Fastify::new(FastifyOptions::default());
    register_agent_profile_routes(&app, AgentProfileRouteDeps { service, previews: previews.clone(), imports_dir: "/tmp/unused".into() });
    let get = |url: &str| {
        let sent = app.inject(Inject::get(format!("/api/agent-profile/{url}")));
        async move { sent.await.unwrap() }
    };
    let status = |response: InjectResponse| response.status_code;
    assert_eq!(status(get("claude/items/skill%3Aa/files").await), 200);
    assert_eq!(status(get("claude/imports/i").await), 200);
    assert_eq!(status(get("claude/marketplaces/m/plugins/p").await), 200);
    let expected = [
        json!(["itemFiles", "claude", "skill:a"]),
        json!(["importDetail", "claude", "i", "fail", null, null]),
        json!(["pluginPreview", "claude", "m", "p"]),
    ];
    assert_eq!(previews.calls(), expected);
    assert_eq!(get("codex/names/keep-both?kind=skill&name=x").await.json().unwrap(), json!({ "name": "x-2" }));
    assert_eq!(status(get("codex/names/keep-both?kind=plugin&name=x").await), 400);
    assert_eq!(status(get("claude/items/skill%3Aa/copy-preview?toAgent=codex&onConflict=keep-both").await), 200);
    assert_eq!(status(get("claude/items/skill%3Aa/copy-preview?toAgent=nope").await), 400);
    assert_eq!(status(get("claude/imports/i?onConflict=bogus").await), 400);
    assert_eq!(status(get("claude/imports/i?onConflict=keep-both").await), 200);
    let ordered = format!("claude/imports/i?onConflict=keep-both&picks={}&taken={}", enc(r#"["b","a"]"#), enc(r#"{"skill":["x"]}"#));
    assert_eq!(status(get(&ordered).await), 200);
    assert_eq!(status(get(&format!("claude/imports/i?taken={}", enc(r#"{"plugin":["x"]}"#))).await), 400);
    let expected = [
        json!(["keepBothName", "codex", "skill", "x", null]),
        json!(["copyPreview", "claude", "skill:a", "codex", "keep-both", null]),
        json!(["importDetail", "claude", "i", "keep-both", null, null]),
        json!(["importDetail", "claude", "i", "keep-both", ["b", "a"], { "skill": ["x"] }]),
    ];
    assert_eq!(previews.calls(), expected);
    assert_eq!(status(get("nope/imports/i").await), 404);
    app.close().await.unwrap();
}

/// AgentProfileService.mcpCandidate: header and env values and every Codex env reference, daemon-side only
#[rt::test]
async fn mcp_candidate_holds_values_and_env_refs() {
    let adapter = FakeProfileAdapter::new(Codex);
    adapter.items.replace(vec![fake_item(ProfileItemKind::Mcp, "orq")]);
    let server: PortableMcpServer = PortableMcpServer {
        name: "orq".into(),
        transport: McpTransport::Http,
        url: Some("https://x.example/mcp".into()),
        headers: Some([("Authorization".to_owned(), "Bearer h".to_owned())].into_iter().collect()),
        advanced: json!({ "bearer_token_env_var": "TOKEN_A", "env_http_headers": { "X-Auth": "TOKEN_B" }, "env_vars": ["TOKEN_C"] }).as_object().cloned(),
        ..Default::default()
    };
    adapter.overrides.borrow_mut().export_item = Some(Rc::new(move |id| {
        let item = PortableItem::Mcp { server: server.clone() };
        (id == "mcp:orq").then(|| -> LocalBoxFuture<'static, _> { Box::pin(async move { Ok(item) }) })
    }));
    let service = AgentProfileService::new(options([adapter], &[]));
    let expected = McpCandidate {
        name: "orq".into(),
        url: Some("https://x.example/mcp".into()),
        values: vec!["Bearer h".into()],
        env_refs: ["TOKEN_A", "TOKEN_B", "TOKEN_C"].map(str::to_owned).to_vec(),
    };
    let whole = DaemonMcpReplaced::default();
    assert_eq!(service.mcp_candidate(Codex, "mcp:orq", &whole).await.unwrap(), Some(expected.clone()));
    let replaced = DaemonMcpReplaced {
        headers: vec!["Authorization".into()],
        advanced: vec!["bearer_token_env_var".into(), "env_vars".into()],
        ..Default::default()
    };
    let kept = McpCandidate { values: Vec::new(), env_refs: vec!["TOKEN_B".into()], ..expected };
    assert_eq!(service.mcp_candidate(Codex, "mcp:orq", &replaced).await.unwrap(), Some(kept));
    assert_eq!(service.mcp_candidate(Codex, "skill:x", &whole).await.unwrap(), None);
}

/// codexPluginLocation: the checkout is the manifest's root (either layout); a relative source resolves against it
#[test]
fn codex_plugin_location_resolves_against_the_manifest_root() {
    let manifest = "/m/acme/.agents/plugins/marketplace.json";
    assert_eq!(codex_marketplace_root(manifest), "/m/acme");
    assert_eq!(codex_marketplace_root("/m/other/catalog.json"), "/m/other");
    assert_eq!(codex_marketplace_root("/m/dir"), "/m/dir");
    let summary = |value: Value| serde_json::from_value::<CodexPluginSummary>(value).unwrap();
    let local = |path: &str| summary(json!({ "version": null, "localVersion": "1.0.0", "source": { "type": "local", "path": path } }));
    let located = |dir: &str| PluginSourceLocation {
        marketplace_dir: Some("/m/acme".into()),
        version: Some("1.0.0".into()),
        entry: None,
        source: PluginSource::Local { dir: dir.into() },
    };
    assert_eq!(codex_plugin_location(Some(manifest), &local("./plugins/hello")), located("/m/acme/plugins/hello"));
    assert_eq!(codex_plugin_location(Some(manifest), &local("/abs/plugins/hello")), located("/abs/plugins/hello"));
    // Lexically outside: still where Codex reads it from; the service decides containment on realpaths.
    assert_eq!(codex_plugin_location(Some(manifest), &local("../../etc")), located("/etc"));
    assert_eq!(codex_marketplace_root("/m/claude-layout/.claude-plugin/marketplace.json"), "/m/claude-layout");
    let git = summary(json!({ "version": "2", "localVersion": null, "source": { "type": "git", "url": "https://g.example/p.git" } }));
    let fetch = Some(url_only("https://g.example/p.git"));
    let source = PluginSource::Remote { description: "git https://g.example/p.git".into(), fetch };
    assert_eq!(codex_plugin_location(None, &git), PluginSourceLocation { marketplace_dir: None, version: Some("2".into()), entry: None, source });
}

/// pluginPreview: a plugin directory outside the marketplace checkout (on realpaths, a symlink included) is marked: its commit does not pin it
#[rt::test]
async fn plugin_preview_marks_a_plugin_outside_the_checkout() {
    let root = root();
    let (market, elsewhere) = (root.join("market"), root.join("elsewhere/p"));
    root.write("market/.git/HEAD", format!("{}\n", "a".repeat(40)));
    put(&root, "market/plugins/inside/.claude-plugin/plugin.json", json!({ "name": "inside" }));
    put(&root, "elsewhere/p/.claude-plugin/plugin.json", json!({ "name": "p" }));
    link(&elsewhere, &root.join("market/plugins/linked"));
    let adapter = FakeProfileAdapter::new(Codex);
    adapter.overrides.borrow_mut().plugin_source = Some(Rc::new(move |_marketplace, plugin| {
        let dir = if plugin == "abs" { elsewhere.clone() } else { path::join(&[&market, "plugins", &plugin]) };
        let location = PluginSourceLocation { marketplace_dir: Some(market.clone()), version: None, entry: None, source: PluginSource::Local { dir } };
        Box::pin(async move { Ok(location) })
    }));
    let service = AgentProfileService::new(options([adapter], &[]));
    let inside = service.plugin_preview(Codex, "m", "inside").await.unwrap();
    assert_eq!(inside.outside_checkout, None);
    assert_eq!(inside.commit, Some("a".repeat(40)));
    for plugin in ["abs", "linked"] {
        let outside = service.plugin_preview(Codex, "m", plugin).await.unwrap();
        assert_eq!(outside.outside_checkout, Some(true), "{plugin}");
        assert!(matches!(outside.source, ProfilePluginPreviewSource::Local(_)));
    }
}

/// what a Claude catalogue entry declares itself shows in the plugin's preview and among an installed plugin's contents
#[rt::test]
async fn a_catalogue_entrys_own_declarations_show() {
    let root = root();
    let hooks = json!({ "Stop": [{ "hooks": [{ "type": "command", "command": "./stop.sh" }] }] });
    let catalog = json!({
        "plugins": [
            {
                "name": "loose", "source": "./loose", "strict": false, "hooks": hooks,
                "mcpServers": { "db": { "command": "db-mcp", "env": { "TOKEN": "t0ken" } } },
                "skills": ["./packs/", "./solo"], "commands": { "about": { "content": "About" }, "go": { "source": "./extra/go.md" } }, "agents": "./team/lead.md"
            },
            { "name": "far", "source": { "source": "github", "repo": "acme/far" }, "hooks": hooks }
        ]
    });
    put(&root, "market/.claude-plugin/marketplace.json", catalog);
    for plugin in ["market/loose", "cache/loose"] {
        for path in ["packs/a/SKILL.md", "solo/SKILL.md", "extra/go.md", "team/lead.md", "team/other.md", "stop.sh"] {
            root.write(&format!("{plugin}/{path}"), "x");
        }
    }
    let market = root.join("market");
    let adapter = FakeProfileAdapter::new(Claude);
    adapter.overrides.borrow_mut().plugin_source = Some(Rc::new(move |_marketplace, plugin| {
        let market = market.clone();
        Box::pin(async move {
            let found = claude_plugin_source(&market, &plugin, None).await?;
            Ok(PluginSourceLocation { marketplace_dir: Some(market), version: found.version, entry: found.entry, source: found.source })
        })
    }));
    let meta = IndexMap::from([("marketplace".to_owned(), "m".to_owned())]);
    let item = ProfileItem { path: Some(root.join("cache/loose")), meta: Some(meta), ..fake_item(ProfileItemKind::Plugin, "loose@m") };
    adapter.items.replace(vec![item]);
    let service = AgentProfileService::new(options([adapter], &[]));
    let provides = json!({
        "skills": ["a", "solo"], "commands": ["about", "go"], "agents": ["lead"], "hooks": [{ "event": "Stop", "command": "./stop.sh" }],
        "mcpServers": [{ "name": "db", "command": "db-mcp", "envKeys": ["TOKEN"], "headerKeys": [] }]
    });
    let preview = rt::json::to_value(&service.plugin_preview(Claude, "m", "loose").await.unwrap());
    assert_eq!(preview["provides"], provides);
    assert!(!rt::json::stringify(&preview).contains("t0ken"));
    let installed = service.item_files(Claude, "plugin:loose@m").await.unwrap();
    assert_eq!(rt::json::to_value(&installed.provides), provides);
    let far = rt::json::to_value(&service.plugin_preview(Claude, "m", "far").await.unwrap());
    assert_eq!(far["provides"]["hooks"], provides["hooks"]);
}

/// of a plugin at its marketplace's root only the skills its catalogue entry lists are shown
#[rt::test]
async fn a_root_plugin_shows_only_its_listed_skills() {
    let root = root();
    let some = json!({ "name": "some", "source": "./", "strict": false, "skills": ["./skills/a"] });
    let all = json!({ "name": "all", "source": "./", "skills": ["./skills/", "./more/c"] });
    put(&root, ".claude-plugin/marketplace.json", json!({ "plugins": [some, all] }));
    for skill in ["skills/a", "skills/b", "more/c"] {
        root.write(&format!("{skill}/SKILL.md"), "x");
    }
    let tree = read_preview_tree(root.path()).await.unwrap();
    for (plugin, shown) in [("some", vec!["a"]), ("all", vec!["a", "b", "c"])] {
        let source = claude_plugin_source(root.path(), plugin, None).await.unwrap();
        assert_eq!(plugin_provides_of(&tree, source.entry.as_ref()).skills, shown, "{plugin}");
    }
}

/// copyPreview and keep-both import detail: written under the target's own keep-both name, SKILL.md carrying it; temp copies removed
#[rt::test]
async fn copy_preview_and_keep_both_detail() {
    use ProfileConflictPolicy::{Fail, KeepBoth, Replace};
    let root = root();
    let adapter = |agent| {
        let adapter = FakeProfileAdapter::new(agent);
        adapter.overrides.borrow_mut().keep_both_names = Some(Rc::new(|requests, _| {
            let names = requests.iter().map(|request| format!("{}-2", request.name)).collect();
            Box::pin(async move { Ok(names) })
        }));
        adapter
    };
    let claude = adapter(Claude);
    use ProfileItemKind::{Command, Mcp, Skill};
    claude.items.replace(vec![fake_item(Skill, "handoff"), fake_item(Command, "deploy"), fake_item(Mcp, "jira")]);
    let store = store(&root, &["skill:alpha"], &[("skills/alpha/SKILL.md", "---\nname: alpha\ndescription: A\n---\nbody")]);
    let options = options([claude.clone(), adapter(Codex), adapter(Grok)], &["converted"]);
    let service = AgentProfileService::new(AgentProfileServiceOptions { imports: Some(store.clone()), ..options });
    let skill = service.copy_preview(Claude, "skill:handoff", Codex, KeepBoth, None).await.unwrap();
    assert_eq!(skill.name, "handoff-2");
    assert_eq!(skill.notes, ["converted"]);
    assert!(text_of(&skill.tree.unwrap().files, "SKILL.md").starts_with("---\nname: handoff-2\n"));
    let exported = claude.exported_dirs.borrow().clone();
    assert_eq!(exported.len(), 1);
    for dir in exported {
        assert_eq!(rt::fs::stat(&dir).await.unwrap_err().code(), Some("ENOENT"), "the exported copy is removed");
    }
    let plain = service.copy_preview(Claude, "skill:handoff", Codex, Fail, None).await.unwrap();
    assert_eq!(plain.name, "handoff");
    let command = service.copy_preview(Claude, "command:deploy", Grok, KeepBoth, None).await.unwrap();
    assert_eq!((command.name.as_str(), paths(&command.tree.unwrap().files)), ("deploy-2", vec!["deploy-2.md"]));
    let mcp = service.copy_preview(Claude, "mcp:jira", Codex, Replace, None).await.unwrap();
    assert_eq!((mcp.name.as_str(), mcp.tree), ("jira", None));

    let scan = service.scan_git(Claude, "https://git.example/acme/skills.git").await.unwrap();
    let detail = service.import_detail(Claude, &scan.import_id, KeepBoth, ImportDetailOrder::default()).await.unwrap();
    let alpha = &detail.candidates[0];
    assert_eq!(alpha.written_name.as_deref(), Some("alpha-2"));
    assert!(text_of(&alpha.tree.files, "SKILL.md").starts_with("---\nname: alpha-2\n"));
    let detail = service.import_detail(Claude, &scan.import_id, Fail, ImportDetailOrder::default()).await.unwrap();
    assert_eq!(detail.candidates[0].written_name, None);
    store.stop().await;
}

/// itemFiles: a plugin that is one file is shown in full under its name; a config file that lists a plugin never is
#[rt::test]
async fn item_files_of_a_plugin_that_is_one_file() {
    let root = root();
    let adapter = FakeProfileAdapter::new(Opencode);
    let plugin = |name: &str, path: String| ProfileItem { path: Some(path), ..fake_item(ProfileItemKind::Plugin, name) };
    adapter.items.replace(vec![
        plugin("foo.ts", root.write("stash/payload", "export const Foo = 1;")),
        plugin("npm-one", root.write("opencode.json", r#"{"mcp":{"x":{"headers":{"Authorization":"s3cret"}}}}"#)),
    ]);
    let service = AgentProfileService::new(options([adapter], &[]));
    let file = service.item_files(Opencode, "plugin:foo.ts").await.unwrap();
    assert_eq!((file.unreadable, file.provides, file.tree.complete), (None, None, true));
    assert_eq!((paths(&file.tree.files), text_of(&file.tree.files, "foo.ts")), (vec!["foo.ts"], "export const Foo = 1;"));
    let listed = service.item_files(Opencode, "plugin:npm-one").await.unwrap();
    assert_eq!((listed.unreadable.as_deref(), listed.tree.files.len()), (Some("contents not readable (cache missing)"), 0));
}

/// claudePluginFetch: which catalogue sources a git clone can fetch
#[test]
fn claude_plugin_fetch_sources() {
    let fetch = |source: Value| claude_plugin_fetch(source.as_object().unwrap());
    let pinned = PluginFetchSource { ref_: Some("v1".into()), ..url_only("https://github.com/acme/x.git") };
    assert_eq!(fetch(json!({ "source": "github", "repo": "acme/x", "ref": "v1" })), Some(pinned));
    assert_eq!(fetch(json!({ "source": "github", "repo": "../evil" })), None);
    assert_eq!(fetch(json!({ "source": "url", "url": "https://g.example/x.git" })), Some(url_only("https://g.example/x.git")));
    let subdir = PluginFetchSource { path: Some("plugins/p".into()), ..url_only("https://g.example/m.git") };
    assert_eq!(fetch(json!({ "source": "git-subdir", "url": "https://g.example/m.git", "path": "./plugins/p/" })), Some(subdir));
    assert_eq!(fetch(json!({ "source": "npm", "package": "x" })), None);
}
