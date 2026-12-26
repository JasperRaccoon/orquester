//! Port of apps/daemon/src/agent-profile/preview-reads.test.ts
//!
//! The approval-card reads (unified MCP design 2026-10-15 §7.1, §7.2): whole trees with hashes and flags (symlinks never followed, caps →
//! incomplete), a checkout's commit read from `.git`, what a plugin directory ships, Claude's plugin source inside its marketplace, an
//! import scan's detail, and the routes.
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
use orq_api_5::api_pkg::{AgentProfileAgentId::*, ProfileImportSource};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use rt::uri::encode_uri_component as enc;

fn rows(files: &[ProfilePreviewFile]) -> Vec<(&str, &str, Option<&str>)> {
    files.iter().map(|file| (file.path.as_str(), file.flag.map_or("", |flag| flag.as_str()), file.text.as_deref())).collect()
}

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

fn sha(data: impl AsRef<[u8]>) -> String {
    rt::crypto::sha256_hex(data)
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

/// readPreviewTree: text in full, executables and binaries flagged with hashes, symlinks listed not followed, .git skipped
#[rt::test]
async fn read_preview_tree_flags_and_hashes() {
    let root = root();
    root.write("skill/SKILL.md", "---\nname: x\n---\nbody");
    root.write("skill/scripts/run.sh", "#!/bin/sh\necho hi\n");
    sync::chmod(&root.write("skill/scripts/plain.txt", "plain"), 0o755).unwrap();
    let elf = [0x7f, 0x45, 0x4c, 0x46, 0, 1, 2];
    root.write("skill/bin/tool", elf);
    root.write("skill/data.bin", [0xff, 0xfe, 0x00, 0x01]);
    let outside = root.write("outside.txt", "secret elsewhere");
    link(&outside, &root.join("skill/link"));
    root.write("skill/.git/HEAD", "ref: refs/heads/main\n");
    let tree = read_preview_tree(&root.join("skill")).await.unwrap();
    assert!(!rt::json::stringify(&tree).contains("secret elsewhere"), "a symlink is never followed");
    assert!(tree.complete);
    assert_eq!(
        rows(&tree.files),
        [
            ("bin/tool", "executable", None),
            ("data.bin", "binary", None),
            ("link", "symlink", None),
            ("scripts/plain.txt", "executable", Some("plain")),
            ("scripts/run.sh", "executable", Some("#!/bin/sh\necho hi\n")),
            ("SKILL.md", "", Some("---\nname: x\n---\nbody")),
        ]
    );
    let file = |path: &str| tree.files.iter().find(|file| file.path == path).unwrap();
    assert_eq!(file("bin/tool").sha256, sha(elf));
    assert_eq!(file("link").target.as_deref(), Some(outside.as_str()));
    // One file (a command) reads as itself.
    let command = read_preview_tree(&root.join("skill/SKILL.md")).await.unwrap();
    assert_eq!(paths(&command.files), ["SKILL.md"]);
}

/// readPreviewTree: past the byte cap the tree is incomplete, never cut silently
#[rt::test]
async fn read_preview_tree_past_the_cap_is_incomplete() {
    let root = root();
    root.write("big/a.txt", "x".repeat(2 * 1024 * 1024 + 10));
    assert!(!read_preview_tree(&root.join("big")).await.unwrap().complete);
}

/// readGitCommit: a symbolic HEAD through loose and packed refs, a detached HEAD, a worktree's .git file; null elsewhere
#[rt::test]
async fn read_git_commit_layouts() {
    let root = root();
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    root.write("loose/.git/HEAD", "ref: refs/heads/main\n");
    root.write("loose/.git/refs/heads/main", format!("{a}\n"));
    root.write("packed/.git/HEAD", "ref: refs/heads/main\n");
    root.write("packed/.git/packed-refs", format!("# pack-refs with: peeled\n{b} refs/heads/main\n"));
    root.write("detached/.git/HEAD", format!("{b}\n"));
    root.write("wt/.git", format!("gitdir: {}\n", root.join("loose/.git")));
    for (dir, commit) in [("loose", Some(&a)), ("packed", Some(&b)), ("detached", Some(&b)), ("wt", Some(&a)), ("nothing", None)] {
        assert_eq!(read_git_commit(&root.join(dir)).await.as_ref(), commit, "{dir}");
    }
}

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
    let provides = rt::json::to_value(&plugin_provides_of(&read_preview_tree(&plugin).await.unwrap()));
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
    let deploy = ClaudePluginSource { version: Some("1.2.0".into()), source: PluginSource::Local { dir: plugin } };
    assert_eq!(source("deploy").await.unwrap(), deploy);
    let bare = PluginSource::Local { dir: root.join("market/plugins/bare") };
    assert_eq!(source("bare").await.unwrap(), ClaudePluginSource { version: None, source: bare });
    let far = PluginSource::Remote { description: "github acme/far".into(), fetch: Some(url_only("https://github.com/acme/far.git")) };
    assert_eq!(source("far").await.unwrap(), ClaudePluginSource { version: None, source: far });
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

/// ProfileImportStore.inspect: an open scan's source and every candidate in full; a taken scan is gone
#[rt::test]
async fn inspect_answers_an_open_scan_in_full() {
    let root = root();
    let files = &[
        ("skills/alpha/SKILL.md", "---\nname: alpha\ndescription: A\n---\nalpha body"),
        ("skills/alpha/run.sh", "#!/bin/sh\n"),
        ("skills/beta/SKILL.md", "---\nname: beta\ndescription: B\n---\nbeta body"),
        (".git/HEAD", "cccccccccccccccccccccccccccccccccccccccc\n"),
    ];
    let store = store(&root, &["skill:beta"], files);
    let scan = store.scan_git(Claude, "https://git.example/acme/skills.git").await.unwrap();
    let detail = store.inspect(Claude, &scan.import_id).await.unwrap();
    let url = "https://git.example/acme/skills.git".to_owned();
    assert_eq!(detail.source, ProfileImportSource::Git { url, ref_: None, commit: Some("c".repeat(40)) });
    let candidate = |name: &str| detail.candidates.iter().find(|candidate| candidate.name == name).unwrap();
    let alpha = candidate("alpha");
    assert_eq!(
        rows(&alpha.tree.files),
        [("run.sh", "executable", Some("#!/bin/sh\n")), ("SKILL.md", "", Some("---\nname: alpha\ndescription: A\n---\nalpha body"))]
    );
    assert!(candidate("beta").exists);
    let gone = |result: rt::Result<_>| assert!(result.unwrap_err().message().contains("expired or does not exist"));
    gone(store.inspect(Codex, &scan.import_id).await);
    store.take(Claude, &scan.import_id, std::slice::from_ref(&alpha.r#ref)).await.unwrap().release().await;
    gone(store.inspect(Claude, &scan.import_id).await);
    store.stop().await;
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

/// routes: the card reads answer what the service reads, and 503 without it
#[rt::test]
async fn card_read_routes() {
    let previews = Rc::new(Previews::default());
    let service = AgentProfileService::new(options([], &[]));
    let app_with = |previews: Option<Rc<dyn AgentProfilePreviewReads>>| {
        let app = Fastify::new(FastifyOptions::default());
        let deps = AgentProfileRouteDeps { service: service.clone(), previews, imports_dir: "/tmp/unused".into() };
        register_agent_profile_routes(&app, deps);
        app
    };
    let (app, bare) = (app_with(Some(previews.clone())), app_with(None));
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
    let missing = bare.inject(Inject::get("/api/agent-profile/claude/items/skill%3Aa/files")).await.unwrap();
    assert_eq!(missing.status_code, 503);
    app.close().await.unwrap();
    bare.close().await.unwrap();
}

/// pluginProvidesOf: hooks and MCP servers a manifest declares by path (one, or a list) count too
#[rt::test]
async fn plugin_provides_of_declared_paths() {
    let root = root();
    let servers = json!(["./config/servers.json", "${CLAUDE_PLUGIN_ROOT}/more.json"]);
    put(&root, "p/.claude-plugin/plugin.json", json!({ "name": "p", "hooks": "./config/hooks.json", "mcpServers": servers }));
    let hook = |event: &str, command: &str| json!({ "hooks": { event: [{ "hooks": [{ "type": "command", "command": command }] }] } });
    put(&root, "p/config/hooks.json", hook("SessionStart", "echo start"));
    put(&root, "p/config/servers.json", json!({ "mcpServers": { "a": { "command": "a-server" } } }));
    put(&root, "p/more.json", json!({ "b": { "url": "https://b.example/mcp" } }));
    put(&root, "p/hooks/hooks.json", hook("Stop", "echo stop"));
    let provides = plugin_provides_of(&read_preview_tree(&root.join("p")).await.unwrap());
    let mut hooks: Vec<String> = provides.hooks.iter().map(|hook| format!("{}:{}", hook.event, hook.command)).collect();
    hooks.sort();
    assert_eq!(hooks, ["SessionStart:echo start", "Stop:echo stop"]);
    let mut names: Vec<&str> = provides.mcp_servers.iter().map(|server| server.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["a", "b"]);
}

/// ProfileImportStore.inspect shows picks as they will be imported: frontmatter mapped, a Codex command made a skill
#[rt::test]
async fn inspect_shows_picks_as_imported() {
    let root = root();
    let files = &[
        ("skills/alpha/SKILL.md", "---\nname: other-name\ndescription: A\nlicense: MIT\n---\nalpha body"),
        ("commands/pr.md", "---\ndescription: Open a PR\n---\nDo it."),
    ];
    let store = store(&root, &[], files);
    let scan = store.scan_git(Codex, "https://git.example/acme/kit.git").await.unwrap();
    let detail = store.inspect(Codex, &scan.import_id).await.unwrap();
    let noted = |notes: &Option<Vec<String>>, text: &str| notes.iter().flatten().any(|note| note.contains(text));
    let is_alpha = |file: &ProfilePreviewFile| file.text.as_ref().is_some_and(|text| text.contains("alpha body"));
    let alpha = detail.candidates.iter().find(|c| c.kind == ProfileDocumentKind::Skill && c.tree.files.iter().any(is_alpha)).unwrap();
    let skill_text = text_of(&alpha.tree.files, "SKILL.md");
    assert!(skill_text.starts_with(&format!("---\nname: {}\n", alpha.name)), "the name key is the item's name");
    assert!(!skill_text.contains("license"), "keys the agent does not know are dropped");
    assert!(noted(&alpha.notes, "license"));
    let command = detail.candidates.iter().find(|candidate| candidate.name == "pr").unwrap();
    assert_eq!(command.kind, ProfileDocumentKind::Skill);
    assert_eq!(paths(&command.tree.files), ["SKILL.md"]);
    let text = text_of(&command.tree.files, "SKILL.md");
    assert!(text.contains("Do it."));
    assert!(noted(&command.notes, "imported as a skill"));
    assert_eq!(command.tree.files[0].sha256, sha(text), "the hash is the shown text's");
    store.stop().await;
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
    assert_eq!(service.mcp_candidate(Codex, "mcp:orq").await.unwrap(), Some(expected));
    assert_eq!(service.mcp_candidate(Codex, "skill:x").await.unwrap(), None);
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
    assert_eq!(codex_plugin_location(None, &git), PluginSourceLocation { marketplace_dir: None, version: Some("2".into()), source });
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
        let location = PluginSourceLocation { marketplace_dir: Some(market.clone()), version: None, source: PluginSource::Local { dir } };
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

/// readInstalledPlugin: the reported version, symlinked versions only inside the plugin cache, and unreadable reasons
#[rt::test]
async fn installed_plugin_versions_and_unreadable_reasons() {
    let root = root();
    let cache = "home/.codex/plugins/cache/mkt";
    let plugin = root.join(&format!("{cache}/p"));
    let manifest = |dir: &str, name: &str| put(&root, &format!("{dir}/.codex-plugin/plugin.json"), json!({ "name": name }));
    manifest(&format!("{cache}/p/1.0.0"), "p-one");
    manifest(&format!("{cache}/shared-2.0.0"), "p-two");
    link(&root.join(&format!("{cache}/shared-2.0.0")), &path::join(&[&plugin, "2.0.0"]));
    let read = read_installed_plugin(&plugin, Some("2.0.0")).await;
    assert_eq!(read.unreadable, None);
    let text = read.tree.files[0].text.as_ref().unwrap();
    assert!(text.contains("p-two"), "a symlinked version inside the plugin cache is followed");
    let both = read_installed_plugin(&plugin, None).await;
    assert_eq!(paths(&both.tree.files), ["1.0.0/.codex-plugin/plugin.json", "2.0.0/.codex-plugin/plugin.json"]);
    // A version directory leading out of the plugin cache: unreadable, never followed.
    manifest("elsewhere", "evil");
    link(&root.join("elsewhere"), &path::join(&[&plugin, "3.0.0"]));
    let outside = read_installed_plugin(&plugin, Some("3.0.0")).await;
    let why = "contents not readable (the version directory \"3.0.0\" leads outside the plugin cache)";
    assert!(outside.unreadable.unwrap().contains(why));
    assert!(outside.tree.files.is_empty());
    let gone = read_installed_plugin(&root.join(&format!("{cache}/gone")), None).await;
    assert_eq!(gone.unreadable.as_deref(), Some("contents not readable (cache missing)"));
    if rt::os::user_info().unwrap().uid != 0 {
        root.write(&format!("{cache}/locked/1.0.0/x"), "");
        let locked = root.join(&format!("{cache}/locked"));
        sync::chmod(&locked, 0).unwrap();
        let read = read_installed_plugin(&locked, None).await;
        sync::chmod(&locked, 0o755).unwrap();
        let denied = Some("contents not readable (EACCES)");
        assert_eq!(read.unreadable.as_deref(), denied, "a permission error is not a missing cache");
    }
}

/// readInstalledPlugin: the cache root comes from the path as named — an account home reaching the cache through a symlink still follows
/// sibling versions
#[rt::test]
async fn installed_plugin_cache_reached_through_a_symlink() {
    let root = root();
    // The system cache lives under a directory not named plugins/cache; the account home links to it.
    let store = root.join("system/plugin-store");
    put(&root, "system/plugin-store/mkt/shared-2.0.0/.codex-plugin/plugin.json", json!({ "name": "p-two" }));
    link(&path::join(&[&store, "mkt/shared-2.0.0"]), &path::join(&[&store, "mkt/p/2.0.0"]));
    link(&store, &root.join("account/.codex/plugins/cache"));
    let read = read_installed_plugin(&root.join("account/.codex/plugins/cache/mkt/p"), Some("2.0.0")).await;
    assert_eq!(read.unreadable, None);
    assert!(read.tree.files[0].text.as_ref().unwrap().contains("p-two"));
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
