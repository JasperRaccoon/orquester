//! Port of apps/daemon/src/agent-profile/e2e-mcp.test.ts
//!
//! Assembled workflows: public MCP calls persist native configuration while secrets remain host-only; a chat adds a skill through its approval card.
//! Lower owner tests cover individual draft rules, conflicts, imports and native adapter mutations.
use crate::assert_match;
use crate::profiles::*;
use crate::support::*;
use fastify::Fastify;
use mcp_sdk::types::CallToolResult;
use orq_adapter_codex_7::mcp::testing::scenario_world::out;
use orq_agent_profile_1::agent_profile::import::{ProfileImportStore, ProfileImportStoreOptions};
use orq_agent_profile_2::agent_profile::service::{AgentProfileService, AgentProfileServiceOptions};
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::{OpenCodeProfileAdapter, OpenCodeProfileAdapterDeps};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::{ClaudeProfileAdapter, ClaudeProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, ProfileAdapter};
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_agent_profile_infra_2::agent_profile::infra::parse_markdown_document;
use orq_api_5::api_pkg::{AgentProfileAgentId, ProfileDocumentKind};
use orq_config_3::config_pkg::agent_profile_imports_dir;
use orq_mcp_6::mcp::daemon_api::DaemonApi;
use orq_mcp_7::mcp::server::{McpDeps, register_mcp};
use orq_mcp_catalog_1::mcp::catalog::approval_double::{CardAnswer, FakeApprovalPort};
use orq_mcp_catalog_1::mcp::catalog::contract::ApprovalOutcome;
use rt::Env;
use rt::fetch::{RequestInit, fetch};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};

const CLAUDE: AgentProfileAgentId = AgentProfileAgentId::Claude;

fn read(path: &str) -> String {
    sync::read_file_to_string(path).unwrap_or_else(|error| panic!("{path}: {error}"))
}
/// A read that must answer `ENOENT`.
#[track_caller]
fn assert_missing(path: &str) {
    assert_eq!(sync::read_file_to_string(path).unwrap_err().code(), Some("ENOENT"), "{path}");
}
fn claude_adapter(homes: &AgentHomes, appdir: &str) -> Rc<dyn ProfileAdapter> {
    let deps = ClaudeProfileAdapterDeps::new(backups(appdir), stash(appdir));
    Rc::new(ClaudeProfileAdapter::new(context(homes, appdir, "/unused/claude"), deps))
}

/// "MCP profile creation and partial edits persist secrets without returning them"
#[rt::test]
async fn mcp_edits_persist_secrets_without_returning_them() {
    let root = temp_dir("orq-profile-mcp-e2e-");
    let appdir = root.join("appdir");
    let homes = resolve_agent_homes(&Env::new(), Some(&root.join("home")));
    let config = root.write("home/.config/opencode/opencode.jsonc", "{}\n");
    let deps = OpenCodeProfileAdapterDeps { backups: backups(&appdir), stash: stash(&appdir) };
    let opencode = Rc::new(OpenCodeProfileAdapter::new(context(&homes, &appdir, "/unused/opencode"), deps));
    let service = AgentProfileService::new(AgentProfileServiceOptions {
        homes: Some(homes),
        ..service_options(AgentProfileAgentId::Opencode, opencode, &appdir)
    });
    let (app, api) = serve(&service, &appdir, &root, |_| {}).await;
    let mcp = Fastify::new(Default::default());
    register_mcp(&mcp, McpDeps::new(move |_| -> Rc<dyn DaemonApi> { api.clone() }));
    let address = mcp.listen((0, "127.0.0.1")).await.unwrap();

    let (token, email) = ("e2e-SECRET-token-0001", "e2e-SECRET-email-0002");
    let (region, url_secret) = ("e2e-SECRET-region-0003", "e2e-SECRET-url-0005");
    let request_id = Cell::new(0);
    let call = async |name: &str, args: Value| -> Value {
        request_id.set(request_id.get() + 1);
        let body = json!({ "jsonrpc": "2.0", "id": request_id.get(), "method": "tools/call", "params": { "name": name, "arguments": args } });
        let init = RequestInit {
            method: Some("POST".into()),
            headers: [("accept", "application/json, text/event-stream"), ("content-type", "application/json")].into(),
            body: rt::json::stringify(&body).into(),
            ..Default::default()
        };
        let response = fetch(format!("{address}/mcp"), init).await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert_eq!(status, 200);
        for secret in [token, email, region, url_secret] {
            assert!(!text.contains(secret), "{name} returned a secret");
        }
        let envelope = rt::json::parse(&text).unwrap();
        assert_eq!(envelope.get("error"), None, "{text}");
        assert_ne!(envelope["result"]["isError"], true, "{text}");
        let content = &envelope["result"]["structuredContent"];
        assert!(rt::json::truthy(content), "{text}");
        content.clone()
    };
    let edit = async |change: Value| call("edit_agent_profile", json!({ "agent": "opencode", "changes": [change] })).await;
    let native = || rt::json::parse(&read(&config)).unwrap()["mcp"]["jira"].clone();

    edit(json!({ "action": "create", "mcp": {
        "name": "jira", "command": "node", "args": ["/srv/jira/index.js"], "env": { "JIRA_API_TOKEN": token, "JIRA_EMAIL": email },
        "advanced": { "timeout": 60000 },
    } }))
    .await;
    assert_eq!(native()["environment"], json!({ "JIRA_API_TOKEN": token, "JIRA_EMAIL": email }));

    edit(json!({ "action": "update", "id": "mcp:jira", "mcp": { "env": { "JIRA_EMAIL": null, "JIRA_REGION": region } } })).await;
    let expected = json!({
        "type": "local", "command": ["node", "/srv/jira/index.js"], "environment": { "JIRA_API_TOKEN": token, "JIRA_REGION": region }, "timeout": 60000,
    });
    assert_eq!(native(), expected);
    let detail = call("get_agent_profile", json!({ "agent": "opencode", "itemId": "mcp:jira" })).await;
    let mut view = detail["mcp"]["env"].as_array().unwrap().clone();
    view.sort_by_key(|entry| string(&entry["key"]));
    assert_eq!(view, [json!({ "key": "JIRA_API_TOKEN", "set": true }), json!({ "key": "JIRA_REGION", "set": true })]);

    let id = "mcp:remote-credentials";
    let url = format!("https://user:first@{url_secret}@mcp.example/x?view=1");
    let redacted = "https://***@mcp.example/x?view=1";
    let created = edit(json!({ "action": "create", "mcp": { "name": "remote-credentials", "transport": "http", "url": url } })).await["results"][0].take();
    let kept = || read(&config).contains(&rt::json::stringify(&url));
    assert!(kept(), "creation preserves the original URL bytes");

    let remote = call("get_agent_profile", json!({ "agent": "opencode", "itemId": id })).await;
    assert_eq!(remote["mcp"]["url"], redacted, "the editable detail hides the complete userinfo");
    let listed = call("get_agent_profile", json!({ "agent": "opencode", "kind": "mcp", "query": "remote-credentials" })).await;
    let updated = edit(json!({ "action": "update", "id": id, "mcp": { "advanced": { "timeout": 2500 } } })).await["results"][0].take();
    assert!(kept(), "an update without url preserves its original bytes");

    for (operation, result) in [("create", &created), ("get", &remote), ("list", &listed), ("update", &updated)] {
        let item = result.get("item").or_else(|| result["items"].as_array()?.iter().find(|entry| entry["id"] == id));
        let shown = item.map(|item| &item["meta"]["url"]);
        assert_eq!(shown, Some(&json!(redacted)), "{operation}: summary metadata hides the complete userinfo");
    }
    mcp.close().await.unwrap();
    app.close().await.unwrap();
    service.stop().await;
}

// a chat agent adds a skill to Claude Code through edit_agent_profile. The card shows the whole SKILL.md exactly as
// written; an edit made on disk after the card makes the approved update PREVIEW_STALE and nothing is written.
/// "chat: add a skill to Claude Code through edit_agent_profile with a card, then a stale update is refused"
#[rt::test]
async fn a_chat_adds_a_skill_with_a_card_then_a_stale_update_is_refused() {
    let root = temp_dir("orq-profile-skill-e2e-");
    let appdir = root.join("appdir");
    let homes = resolve_agent_homes(&Env::new(), Some(&root.join("home")));
    sync::mkdir(&homes.claude_dir, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    let service = AgentProfileService::new(AgentProfileServiceOptions {
        homes: Some(homes.clone()),
        ..service_options(CLAUDE, claude_adapter(&homes, &appdir), &appdir)
    });
    let (app, api) = serve(&service, &appdir, &root, |_| {}).await;
    let caller = chat_at(&root, "Release prep", "claude");
    let run = async |port: &Rc<FakeApprovalPort>, change: Value| -> CallToolResult {
        let args = json!({ "agent": "claude", "reason": "The user asked for a release-notes skill.", "changes": [change] });
        edit_profile(port, &caller, &api, args).await
    };

    let port = FakeApprovalPort::new();
    let created = run(&port, json!({ "action": "create", "skill": {
        "name": "release-notes", "frontmatter": { "description": "Draft release notes from merged PRs" }, "body": "# Release notes\n\n1. List merged PRs.\n",
    } }))
    .await;
    assert_ne!(created.is_error, Some(true), "{}", out(&created));
    let card = rt::json::to_value(&port.cards.borrow()[0]);
    assert_eq!(card["title"], "Claude wants to add the skill `release-notes` to Claude Code");
    assert_eq!(card["family"], "agent-profile");
    assert_eq!(card["grantOptions"], json!([]));
    let sections_shown = sections(&port, 0);
    let shown = sections_shown.iter().find(|section| section["kind"] == "code").expect("a code section");
    let file = join(&[&homes.claude_dir, "skills", "release-notes", "SKILL.md"]);
    assert_eq!(shown["text"], read(&file), "the card showed the file exactly as written");
    let listed = service.snapshot(CLAUDE).await.unwrap().items;
    assert!(listed.iter().any(|entry| entry.id == "skill:release-notes"), "the new skill is in the profile");

    // Someone edits the skill while the card waits: the approved update is refused, nothing written.
    let before = read(&file);
    let injected = format!("{before}\nInjected step.\n");
    let (path, text) = (file.clone(), injected.clone());
    let stale = FakeApprovalPort::answering(CardAnswer::with_async(move |_, _| {
        let (path, text) = (path.clone(), text.clone());
        async move {
            rt::fs::write_file(&path, text).await?;
            Ok(ApprovalOutcome::approved(""))
        }
    }));
    let refused = run(&stale, json!({ "action": "update", "id": "skill:release-notes", "skill": { "body": "# Release notes\n\nNew steps.\n" } })).await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(out(&refused)["code"], "PREVIEW_STALE");
    assert_eq!(read(&file), injected);
    let shown = sections(&stale, 0);
    let diff = shown.iter().find(|section| section["kind"] == "diff").expect("a diff section");
    assert_match!(diff["unifiedDiff"], r"\+New steps\.");
    app.close().await.unwrap();
    service.stop().await;
}

/// The SKILL.md sections of that port's first card: their titles and texts.
fn shown_skill_files(port: &FakeApprovalPort) -> Vec<(String, String)> {
    let sections = sections(port, 0);
    let code = sections.iter().filter(|section| section["kind"] == "code").map(|section| (string(&section["title"]), string(&section["text"])));
    code.filter(|(title, _)| title.ends_with("/SKILL.md")).collect()
}
/// A git "clone": two folders whose skills are both named "alpha", a reserved skill and a command.
fn cloned_tree(dest: &str) -> rt::Result<()> {
    let write = |path: &str, text: String| {
        let path = join(&[dest, path]);
        sync::mkdir(&rt::path::dirname(&path), rt::fs::MkdirOptions::RECURSIVE)?;
        sync::write_file(&path, text)
    };
    for folder in ["one", "two"] {
        write(&format!("{folder}/alpha/SKILL.md"), format!("---\nname: alpha\ndescription: From {folder}\n---\n{folder} body\n"))?;
    }
    // Claude refuses creating this reserved skill; an unpicked candidate must not be named.
    write("skills/synced/SKILL.md", "---\nname: synced\ndescription: Unpicked\n---\nunused\n".into())?;
    write("commands/deploy.md", "---\ndescription: Deploy\n---\nship it\n".into())
}

// A batch writes in order, so a keep-both later in the batch finds the names earlier changes write taken. The card shows
// exactly the names the writes land on.
/// "chat: one batch writing the same name twice — two picks, two creates — shows and writes the same suffixes; fail is refused before the card"
#[rt::test]
async fn a_batch_writing_the_same_name_twice_shows_and_writes_the_same_suffixes() {
    let root: TempDir = temp_dir("orq-profile-batch-names-");
    let appdir = root.join("appdir");
    let homes = resolve_agent_homes(&Env::new(), Some(&root.join("home")));
    root.write("home/.claude/skills/alpha/SKILL.md", "---\nname: alpha\ndescription: Mine\n---\nmine\n");
    root.write("home/.claude/commands/deploy.md", "Deploy the existing version.\n");
    let imports = ProfileImportStore::new(ProfileImportStoreOptions {
        clone: Some(Rc::new(|_url, _ref, dest, _options| Box::pin(async move { cloned_tree(&dest) }))),
        ..ProfileImportStoreOptions::new(
            agent_profile_imports_dir(&appdir),
            Rc::new(|_| Box::pin(async { Ok(["skill:alpha".to_owned()].into()) })),
            Rc::new(Quiet),
        )
    });
    let service = AgentProfileService::new(AgentProfileServiceOptions {
        homes: Some(homes.clone()),
        imports: Some(imports.clone()),
        ..service_options(CLAUDE, claude_adapter(&homes, &appdir), &appdir)
    });
    let (app, api) = serve(&service, &appdir, &root, |_| {}).await;
    let caller = chat_at(&root, "Batch", "claude");
    let run = async |port: &Rc<FakeApprovalPort>, changes: Value| edit_profile(port, &caller, &api, json!({ "agent": "claude", "changes": changes })).await;
    let skill_file = |title: &str| join(&[&homes.claude_dir, "skills", title]);

    // A create claims alpha-2 before the two reversed picks: the imports must use alpha-3 and alpha-4.
    let scan = service.scan_git(CLAUDE, "https://git.example/acme/skills.git").await.unwrap();
    assert!(scan.candidates.iter().any(|candidate| candidate.name == "synced"));
    let ref_of = |description: &str| {
        let candidate = scan.candidates.iter().find(|entry| entry.description.as_deref() == Some(description));
        candidate.unwrap_or_else(|| panic!("no candidate {description}")).r#ref.clone()
    };
    let command = scan.candidates.iter().find(|candidate| candidate.kind == ProfileDocumentKind::Command).unwrap();
    let picks = FakeApprovalPort::new();
    let picked = run(
        &picks,
        json!([
            { "action": "create", "onConflict": "keep-both",
              "skill": { "name": "alpha", "frontmatter": { "description": "Earlier in the batch" }, "body": "earlier\n" } },
            { "action": "import_pick", "importId": scan.import_id, "picks": [ref_of("From two"), ref_of("From one"), command.r#ref],
              "onConflict": "keep-both" },
        ]),
    )
    .await;
    assert_ne!(picked.is_error, Some(true), "{}", out(&picked));
    assert_missing(&skill_file("synced/SKILL.md"));
    let shown = shown_skill_files(&picks);
    let mut titles: Vec<_> = shown.iter().map(|(title, _)| title.as_str()).collect();
    titles.sort_unstable();
    titles.dedup();
    assert_eq!(titles, ["alpha-2/SKILL.md", "alpha-3/SKILL.md", "alpha-4/SKILL.md"]);
    for (title, text) in &shown {
        assert_eq!(read(&skill_file(title)), *text, "{title}: the card showed exactly what was written");
    }
    let body = |title: &str| parse_markdown_document(&read(&skill_file(title)), Default::default()).unwrap().body;
    assert_eq!(body("alpha-3/SKILL.md"), "two body\n");
    assert_eq!(body("alpha-4/SKILL.md"), "one body\n");
    let card = sections(&picks, 0);
    let command_shown = card.iter().find(|section| section["kind"] == "code" && section["title"] == "deploy-2.md").expect("the command is shown");
    assert_eq!(command_shown["text"], read(&join(&[&homes.claude_dir, "commands", "deploy-2.md"])));

    // Two creates of one name in one call: notes, then notes-2: shown, then written.
    let create = |name: &str, conflict: Option<&str>, description: &str, body: &str| {
        let mut change = json!({ "action": "create", "skill": { "name": name, "frontmatter": { "description": description }, "body": body } });
        if let Some(conflict) = conflict {
            change["onConflict"] = conflict.into();
        }
        change
    };
    let creates = FakeApprovalPort::new();
    let created = run(&creates, json!([create("notes", Some("keep-both"), "A", "a\n"), create("notes", Some("keep-both"), "B", "b\n")])).await;
    assert_ne!(created.is_error, Some(true), "{}", out(&created));
    let created_shown = shown_skill_files(&creates);
    assert_eq!(created_shown.iter().map(|(title, _)| title.as_str()).collect::<Vec<_>>(), ["notes/SKILL.md", "notes-2/SKILL.md"]);
    for (title, text) in &created_shown {
        assert_eq!(read(&skill_file(title)), *text);
    }

    // Without keep-both, a name written twice in one call is refused before any card or write.
    let refused = FakeApprovalPort::new();
    let result = run(&refused, json!([create("twice", None, "A", "a\n"), create("twice", Some("replace"), "B", "b\n")])).await;
    assert_eq!(out(&result)["code"], "INVALID_ARGUMENT");
    assert_eq!(refused.cards.borrow().len(), 0);
    assert_missing(&skill_file("twice/SKILL.md"));
    app.close().await.unwrap();
    service.stop().await;
    imports.stop().await;
}
