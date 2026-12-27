//! Port of apps/daemon/src/agent-profile/daemon-mcp.test.ts
//!
//! Daemon-pointing MCP detection (unified MCP design 2026-10-15 §12.1, §14.2.8): bearer and URL matches, the `orquester` name, every CLI's
//! config shape, user configs of the system home and of every managed account home, project-level configs, the per-project filter, and the
//! routes, which never echo a credential.
use super::*;
use crate::agent_profile::homes::resolve_agent_homes;
use fastify::{FastifyOptions, Inject, InjectResponse};
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use rt::uri::encode_uri_component as enc;
use serde_json::json;
use std::cell::RefCell;

/// base64("user:$2a$12$secret-hash")
const BEARER: &str = "dXNlcjokMmEkMTIkc2VjcmV0LWhhc2g=";
const PORT: i64 = 47831;
const LOOPBACK: &str = "http://localhost:47831/mcp";

/// `identity()`; `accepts: false` is its override `verifyBearer: () => false`.
struct Identity {
    accepts: bool,
}
impl DaemonMcpIdentity for Identity {
    fn verify_bearer(&self, token: &str) -> bool {
        self.accepts && token == BEARER
    }
    fn http_port(&self) -> Option<i64> {
        Some(PORT)
    }
    fn public_origins(&self) -> Vec<String> {
        vec!["https://orq.example.com".into()]
    }
    fn env(&self, name: &str) -> Option<String> {
        match name {
            "ORQ_TOKEN" => Some(BEARER.into()),
            "OTHER" => Some("nothing".into()),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Lines(RefCell<Vec<String>>);
impl Logger for Lines {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

struct Fixture {
    root: TempDir,
    homes: AgentHomes,
    workspaces: String,
    project: String,
    other: String,
}
impl Fixture {
    fn new() -> Self {
        let root = temp_dir("orq-daemon-mcp-");
        let real = sync::realpath(root.path()).unwrap();
        let workspaces = join(&[&real, "workspaces"]);
        let (project, other) = (join(&[&workspaces, "acme", "api"]), join(&[&workspaces, "acme", "web"]));
        mkdir(&project);
        mkdir(&other);
        let homes = resolve_agent_homes(&rt::Env::new(), Some(&join(&[&real, "home"])));
        Self { root, homes, workspaces, project, other }
    }
    /// Its detector; `list`: the all-projects view lists its workspaces.
    fn detector(&self, list: bool, accounts: Vec<(AgentProfileAgentId, DaemonMcpAccountHome)>, logger: Option<Rc<dyn Logger>>) -> Rc<DaemonMcpDetector> {
        let (root, listed) = (self.workspaces.clone(), self.workspaces.clone());
        let sources = DaemonMcpSources {
            homes: self.homes.clone(),
            account_homes: Rc::new(move |agent| {
                let own = accounts.iter().filter(|(of, _)| *of == agent).map(|(_, account)| account.clone()).collect();
                Box::pin(async move { Ok(own) })
            }),
            projects: Rc::new(move || {
                let listed = listed.clone();
                Box::pin(async move { Ok(if list { list_project_dirs(&listed).await } else { Vec::new() }) })
            }),
            workspaces_root: Rc::new(move || root.clone()),
            logger,
        };
        Rc::new(DaemonMcpDetector::new(Rc::new(Identity { accepts: true }), sources))
    }
}

fn mkdir(path: &str) {
    sync::mkdir(path, rt::fs::MkdirOptions::RECURSIVE).unwrap();
}

fn write(path: &str, text: impl AsRef<str>) {
    mkdir(&dirname(path));
    sync::write_file(path, text.as_ref()).unwrap();
}

fn write_json(path: &str, value: Value) {
    write(path, rt::json::stringify(&value));
}

fn by_key(servers: &[DaemonPointingServer]) -> Vec<String> {
    let project = |server: &DaemonPointingServer| server.project_path.clone().unwrap_or_default();
    let key = |s: &DaemonPointingServer| format!("{}|{}|{}|{}|{}|{}", s.agent, s.home, s.scope, project(s), s.name, s.reason);
    sorted(servers.iter().map(key))
}

fn sorted(rows: impl IntoIterator<Item = impl Into<String>>) -> Vec<String> {
    let mut rows: Vec<String> = rows.into_iter().map(Into::into).collect();
    rows.sort();
    rows
}

fn names(servers: &[DaemonPointingServer]) -> Vec<String> {
    sorted(servers.iter().map(|server| server.name.as_str()))
}

fn within(project: &str, cwd: Option<&str>) -> DaemonMcpDetectOptions {
    DaemonMcpDetectOptions { project_path: Some(project.to_owned()), cwd: cwd.map(str::to_owned) }
}

fn local_app(detector: Rc<DaemonMcpDetector>) -> Fastify {
    let app = Fastify::new(FastifyOptions::default());
    register_daemon_mcp_servers_routes(&app, DaemonMcpServersRoutesDeps { detector, mode: DaemonMcpRoutesMode::Local, current: None });
    app
}

async fn get(app: &Fastify, query: &str) -> InjectResponse {
    app.inject(Inject::get(format!("/api/agent-profile/daemon-mcp-servers{query}"))).await.unwrap()
}

/// urlReachesDaemon: loopback on the daemon's port with path /mcp, or a configured origin
#[test]
fn url_reaches_daemon_on_loopback_or_an_origin() {
    let origins = ["https://orq.example.com".to_owned()];
    for url in [
        "http://[::ffff:127.0.0.1]:47831/mcp",
        "http://[::ffff:7f00:1]:47831/mcp",
        "http://127.0.0.1:47831/mcp",
        "http://localhost:47831/mcp/",
        "http://[::1]:47831/mcp",
        "http://0.0.0.0:47831/mcp",
        "http://127.1.2.3:47831/mcp",
        "https://orq.example.com/mcp",
        "https://ORQ.example.com:443/mcp",
    ] {
        assert!(url_reaches_daemon(url, Some(PORT), &origins), "{url}");
    }
    for url in [
        "http://127.0.0.1:47832/mcp",
        "http://127.0.0.1:47831/api",
        "http://10.0.0.1:47831/mcp",
        "http://[::ffff:10.0.0.1]:47831/mcp",
        "https://evil.example.com/mcp",
        "http://orq.example.com/mcp",
        "not a url",
    ] {
        assert!(!url_reaches_daemon(url, Some(PORT), &origins), "{url}");
    }
}

/// pointingReason: a bearer in a header, an argument or an env reference; the URL; the name; bearer wins
#[test]
fn pointing_reason_order() {
    use DaemonPointingReason::{Bearer, Name, Url};
    let reason = |name: &str, url: Option<&str>, values: &[&str], env_refs: &[&str], accepts: bool| {
        let owned = |list: &[&str]| list.iter().map(|&text| text.to_owned()).collect();
        let candidate = McpCandidate { name: name.into(), url: url.map(str::to_owned), values: owned(values), env_refs: owned(env_refs) };
        pointing_reason(&candidate, &Identity { accepts })
    };
    let (bearer, header) = (format!("Bearer {BEARER}"), format!("Authorization: Bearer {BEARER}"));
    assert_eq!(reason("x", None, &[&bearer], &[], true), Some(Bearer));
    assert_eq!(reason("x", None, &["--header", &header], &[], true), Some(Bearer));
    assert_eq!(reason("x", None, &["Bearer ${ORQ_TOKEN}"], &[], true), Some(Bearer));
    assert_eq!(reason("x", None, &[], &["ORQ_TOKEN"], true), Some(Bearer));
    let anywhere = reason("x", Some("https://anything.example/mcp"), &[BEARER], &[], true);
    assert_eq!(anywhere, Some(Bearer), "a credential is caught whatever the URL");
    assert_eq!(reason("x", Some("http://127.0.0.1:47831/mcp"), &["Bearer other"], &[], true), Some(Url));
    assert_eq!(reason("x", None, &["-y", "mcp-remote", LOOPBACK], &[], true), Some(Url));
    assert_eq!(reason("orquester", None, &[], &[], true), Some(Name));
    assert_eq!(reason("orquester_remote", Some("https://elsewhere.example/mcp"), &["Bearer nope"], &["OTHER"], true), None);
    assert_eq!(reason("x", None, &[BEARER], &[], false), None);
}

/// detect: every CLI's user config shape in the system home
#[rt::test]
async fn detect_every_user_config_shape() {
    let fx = Fixture::new();
    let local = json!({ "mcpServers": { "local": { "url": LOOPBACK } } });
    write_json(
        &fx.homes.claude_json,
        json!({
            "mcpServers": {
                "orquester_remote": { "type": "http", "url": "https://orq.example.com/mcp", "headers": { "Authorization": format!("Bearer {BEARER}") } },
                "bridge": { "command": "npx", "args": ["-y", "mcp-remote", "http://127.0.0.1:47831/mcp"] },
                "jira": { "command": "node", "args": ["jira.js"], "env": { "TOKEN": "jira-token" } }
            },
            "projects": { fx.project.as_str(): { "mcpServers": { "orquester": { "command": "x" } } }, "/elsewhere": local }
        }),
    );
    let bearer_line = format!("Authorization = \"Bearer {BEARER}\"");
    write(
        &join(&[&fx.homes.codex_home, "config.toml"]),
        [
            "[mcp_servers.orq]",
            "url = \"https://unrelated.example/mcp\"",
            "bearer_token_env_var = \"ORQ_TOKEN\"",
            "",
            "[mcp_servers.orq2]",
            "url = \"https://x.example/mcp\"",
            "[mcp_servers.orq2.http_headers]",
            &bearer_line,
            "",
            "[mcp_servers.fine]",
            "command = \"fine\"",
        ]
        .join("\n"),
    );
    let grok = ["[mcp_servers.orquester]", "command = \"something\"", "", "[mcp_servers.g]", "url = \"http://localhost:47831/mcp\""];
    write(&join(&[&fx.homes.grok_home, "config.toml"]), grok.join("\n"));
    write(
        &join(&[&fx.homes.opencode_dir, "opencode.jsonc"]),
        format!(
            r#"{{
    // comments are fine
    "mcp": {{
      "remote": {{ "type": "remote", "url": "https://elsewhere.example/x", "headers": {{ "Authorization": "Bearer {BEARER}" }} }},
      "local": {{ "type": "local", "command": ["npx", "mcp-remote", "http://127.0.0.1:47831/mcp"], "environment": {{ "A": "b" }} }},
      "ok": {{ "type": "local", "command": ["ok"] }},
    }},
  }}"#
        ),
    );
    let logs = Rc::new(Lines::default());
    let servers = fx.detector(true, Vec::new(), Some(logs.clone())).detect(DaemonMcpDetectOptions::default()).await.unwrap();
    let expected = sorted([
        "claude|system|project|/elsewhere|local|url".to_owned(),
        format!("claude|system|project|{}|orquester|name", fx.project),
        "claude|system|user||bridge|url".into(),
        "claude|system|user||orquester_remote|bearer".into(),
        "codex|system|user||orq2|bearer".into(),
        "codex|system|user||orq|bearer".into(),
        "grok|system|user||bridge|url".into(),
        "grok|system|user||g|url".into(),
        "grok|system|user||orquester|name".into(),
        "grok|system|user||orquester_remote|bearer".into(),
        "opencode|system|user||local|url".into(),
        "opencode|system|user||remote|bearer".into(),
    ]);
    assert_eq!(by_key(&servers), expected);
    assert!(!rt::json::stringify(&servers).contains(BEARER), "the result never carries the credential");
    assert!(!logs.0.borrow().join("\n").contains(BEARER));
    // Grok's servers inherited from ~/.claude.json load in every Grok home (a managed account sets only GROK_HOME): flagged allHomes, also
    // when the same name sits in the system Grok config.
    let all_homes = servers.iter().filter(|s| s.all_homes == Some(true)).map(|s| format!("{}|{}", s.agent, s.name));
    assert_eq!(sorted(all_homes), ["grok|bridge", "grok|orquester_remote"]);
    let own = servers.iter().find(|s| s.agent == AgentProfileAgentId::Grok && s.name == "g").unwrap();
    assert_eq!(own.all_homes, None, "a Grok config.toml server stays in its home");
}

/// detect: every managed account home, each file read once, and project-level configs (all projects or one)
#[rt::test]
async fn detect_account_homes_and_project_configs() {
    let fx = Fixture::new();
    let real = sync::realpath(fx.root.path()).unwrap();
    let claude_account = join(&[&real, "accounts/claude/acc1/home"]);
    let codex_account = join(&[&real, "accounts/codex/acc2/home"]);
    // A Claude account keeps its own .claude.json; a Codex account's config.toml is a symlink to the system one.
    let server = |name: &str| json!({ "mcpServers": { name: { "type": "http", "url": LOOPBACK } } });
    write_json(&join(&[&claude_account, ".claude.json"]), server("mine"));
    let codex_config = join(&[&fx.homes.codex_home, "config.toml"]);
    write(&codex_config, "[mcp_servers.shared]\nurl = \"http://127.0.0.1:47831/mcp\"\n");
    mkdir(&codex_account);
    sync::symlink(&codex_config, &join(&[&codex_account, "config.toml"])).unwrap();
    write_json(&join(&[&fx.project, ".mcp.json"]), server("proj"));
    write(&join(&[&fx.project, ".codex/config.toml"]), "[mcp_servers.pc]\nurl = \"https://orq.example.com/mcp\"\n");
    let grok = format!("[mcp_servers.pg]\nheaders = {{ Authorization = \"Bearer {BEARER}\" }}\nurl = \"https://x.example/mcp\"\n");
    write(&join(&[&fx.project, ".grok/config.toml"]), grok);
    write_json(&join(&[&fx.other, "opencode.json"]), json!({ "mcp": { "po": { "type": "remote", "url": LOOPBACK } } }));
    write(&join(&[&fx.other, ".mcp.json"]), "{ not json");
    let accounts = vec![
        (AgentProfileAgentId::Claude, DaemonMcpAccountHome { id: "acc1".into(), home: claude_account }),
        (AgentProfileAgentId::Codex, DaemonMcpAccountHome { id: "acc2".into(), home: codex_account }),
    ];
    let detector = fx.detector(true, accounts, None);
    let expected = sorted([
        "claude|acc1|user||mine|url".to_owned(),
        format!("claude|system|project|{}|proj|url", fx.project),
        "codex|system|user||shared|url".into(),
        format!("codex|system|project|{}|pc|url", fx.project),
        format!("grok|system|project|{}|pg|bearer", fx.project),
        format!("opencode|system|project|{}|po|url", fx.other),
    ]);
    assert_eq!(by_key(&detector.detect(DaemonMcpDetectOptions::default()).await.unwrap()), expected);
    // A chat's manifest asks for its own project only: user configs plus that project's files.
    let expected = sorted([
        "claude|acc1|user||mine|url".to_owned(),
        "codex|system|user||shared|url".into(),
        format!("opencode|system|project|{}|po|url", fx.other),
    ]);
    assert_eq!(by_key(&detector.detect(within(&fx.other, None)).await.unwrap()), expected);
}

/// routes: GET lists flagged servers on both transports; the socket-only check merges the item's current values and never echoes them
#[rt::test]
async fn routes_list_and_check() {
    let fx = Fixture::new();
    let headers = json!({ "Authorization": format!("Bearer {BEARER}") });
    let server = json!({ "type": "http", "url": "https://y.example/mcp", "headers": headers });
    write_json(&fx.homes.claude_json, json!({ "mcpServers": { "o": server } }));
    let detector = fx.detector(false, Vec::new(), None);
    let current: CurrentMcpCandidate = Rc::new(|_agent, id| {
        let current = McpCandidate { name: "o".into(), values: vec![BEARER.into()], ..Default::default() };
        Box::pin(async move { Ok((id == "mcp:o").then_some(current)) })
    });
    let (local, remote) = (Fastify::new(FastifyOptions::default()), Fastify::new(FastifyOptions::default()));
    let deps = DaemonMcpServersRoutesDeps { detector: detector.clone(), mode: DaemonMcpRoutesMode::Local, current: Some(current) };
    register_daemon_mcp_servers_routes(&local, deps);
    register_daemon_mcp_servers_routes(&remote, DaemonMcpServersRoutesDeps { detector, mode: DaemonMcpRoutesMode::Remote, current: None });
    for app in [&local, &remote] {
        let response = get(app, "").await;
        assert_eq!(response.status_code, 200);
        let expected = json!({ "servers": [
            { "agent": "claude", "home": "system", "scope": "user", "name": "o", "reason": "bearer" },
            { "agent": "grok", "home": "system", "scope": "user", "name": "o", "reason": "bearer", "allHomes": true }
        ] });
        assert_eq!(response.json().unwrap(), expected);
        assert!(!response.body().contains(BEARER));
    }
    assert_eq!(get(&local, "?projectPath=relative").await.status_code, 400);
    let check = |app: &Fastify, payload: Value| {
        let sent = app.inject(Inject::post("/api/agent-profile/daemon-mcp-servers/check").payload(payload));
        async move { sent.await.unwrap() }
    };
    let refused = check(&remote, json!({ "agent": "claude", "name": "o" })).await;
    assert_eq!(refused.status_code, 404, "the check is socket-only");
    for (payload, reason) in [
        (json!({ "agent": "claude", "name": "o", "values": ["nothing"] }), json!(null)),
        (json!({ "agent": "claude", "id": "mcp:o", "name": "o", "values": ["nothing"] }), json!("bearer")),
        (json!({ "agent": "claude", "name": "z", "url": LOOPBACK }), json!("url")),
    ] {
        assert_eq!(check(&local, payload).await.json().unwrap(), json!({ "reason": reason }));
    }
    assert_eq!(check(&local, json!({ "agent": "claude", "name": "o", "values": [1] })).await.status_code, 400);
    local.close().await.unwrap();
    remote.close().await.unwrap();
}

/// a projectPath filter must realpath inside the workspaces root; outside (or through a symlink out) it is refused, never read
#[rt::test]
async fn a_project_path_must_lie_inside_the_workspaces() {
    let fx = Fixture::new();
    let real = sync::realpath(fx.root.path()).unwrap();
    let outside = join(&[&real, "outside"]);
    write_json(&join(&[&outside, ".mcp.json"]), json!({ "mcpServers": { "leak": { "url": LOOPBACK } } }));
    let escape = join(&[&fx.workspaces, "acme", "escape"]);
    sync::symlink(&outside, &escape).unwrap();
    let app = local_app(fx.detector(false, Vec::new(), None));
    for project_path in [&outside, &escape, &fx.workspaces, &join(&[&real, "missing"])] {
        let response = get(&app, &format!("?projectPath={}", enc(project_path))).await;
        assert_eq!(response.status_code, 400, "{project_path}");
        assert!(!response.body().contains("leak"));
    }
    assert_eq!(get(&app, &format!("?projectPath={}", enc(&fx.project))).await.status_code, 200);
    app.close().await.unwrap();
}

/// a chat in a subdirectory: every directory from the project down to its cwd is scanned, nothing outside
#[rt::test]
async fn a_chat_in_a_subdirectory() {
    let fx = Fixture::new();
    let project = &fx.project;
    let sub = join(&[project, "packages"]);
    let cwd = join(&[&sub, "app"]);
    let sibling = join(&[project, "docs"]);
    mkdir(&cwd);
    let server = |name: &str| json!({ "mcpServers": { name: { "url": LOOPBACK } } });
    let toml = |name: &str| format!("[mcp_servers.{name}]\nurl = \"{LOOPBACK}\"\n");
    // Claude local scope keyed by the cwd and by the project root; one keyed by a sibling is not loaded.
    let projects = json!({
        cwd.as_str(): server("localCwd"),
        project.as_str(): server("localRoot"),
        sibling.as_str(): server("localSibling")
    });
    write_json(&fx.homes.claude_json, json!({ "projects": projects }));
    write_json(&join(&[project, ".mcp.json"]), server("rootMcp"));
    write(&join(&[&sub, ".codex/config.toml"]), toml("subCodex"));
    write_json(&join(&[&cwd, "opencode.json"]), json!({ "mcp": { "cwdOpencode": { "type": "remote", "url": LOOPBACK } } }));
    write(&join(&[&cwd, ".grok/config.toml"]), toml("cwdGrok"));
    write_json(&join(&[&sibling, ".mcp.json"]), server("siblingMcp"));
    let detector = fx.detector(false, Vec::new(), None);
    let expected = sorted([
        format!("claude|system|project|{cwd}|localCwd|url"),
        format!("claude|system|project|{project}|localRoot|url"),
        format!("claude|system|project|{project}|rootMcp|url"),
        format!("codex|system|project|{sub}|subCodex|url"),
        format!("grok|system|project|{cwd}|cwdGrok|url"),
        format!("opencode|system|project|{cwd}|cwdOpencode|url"),
    ]);
    assert_eq!(by_key(&detector.detect(within(project, Some(&cwd))).await.unwrap()), expected);
    // Without a cwd: the project root's configs only.
    let expected =
        sorted([format!("claude|system|project|{project}|localRoot|url"), format!("claude|system|project|{project}|rootMcp|url")]);
    assert_eq!(by_key(&detector.detect(within(project, None)).await.unwrap()), expected);
    // A cwd outside the project (or missing) is refused, never read; cwd needs projectPath.
    let app = local_app(detector);
    let query = |cwd: &str| format!("?projectPath={}&cwd={}", enc(project), enc(cwd));
    for bad in [&fx.other, &join(&[project, "missing"]), &fx.workspaces] {
        assert_eq!(get(&app, &query(bad)).await.status_code, 400, "{bad}");
    }
    assert_eq!(get(&app, &format!("?cwd={}", enc(&cwd))).await.status_code, 400);
    assert_eq!(get(&app, &query("relative")).await.status_code, 400);
    let ok = get(&app, &query(&cwd)).await;
    assert_eq!(ok.status_code, 200);
    assert!(ok.json_as::<DaemonMcpServersResponse>().unwrap().servers.iter().any(|server| server.name == "cwdOpencode"));
    app.close().await.unwrap();
}

/// codexLoadingHomes: Codex's own trust rules (probed on 0.159.0)
#[test]
fn codex_trust_rules() {
    const P: &str = "/w/acme/api";
    const SUB: &str = "/w/acme/api/sub";
    const DEEPER: &str = "/w/acme/api/sub/deeper";
    let loading = |dir: &str, cwd: &str, git_root: Option<&str>, entries: &[(&str, &str)]| {
        let levels = entries.iter().map(|&(dir, level)| (dir.to_owned(), level.to_owned())).collect();
        codex_loading_homes(dir, cwd, git_root, &[CodexHomeTrust { home: "system".into(), levels }])
    };
    let none: [&str; 0] = [];
    // In a git repository: each directory from its root down to the cwd, by its own entry, else the root's.
    assert_eq!(loading(SUB, DEEPER, Some(P), &[(P, "trusted")]), ["system"]);
    assert_eq!(loading(P, DEEPER, Some(P), &[(SUB, "trusted")]), none, "an inner directory's trust is not the root's");
    assert_eq!(loading(DEEPER, DEEPER, Some(P), &[(SUB, "trusted")]), none, "nor its children's");
    assert_eq!(loading(SUB, DEEPER, Some(P), &[(P, "trusted"), (SUB, "untrusted")]), none, "an explicit untrusted wins");
    assert_eq!(loading("/w/acme/api/docs", SUB, Some(P), &[(P, "trusted")]), none, "never a sibling of the cwd");
    // Outside a repository: the cwd's directory alone, by its own entry.
    assert_eq!(loading(P, SUB, None, &[(P, "trusted")]), none);
    assert_eq!(loading(SUB, SUB, None, &[(SUB, "trusted")]), ["system"]);
    // No entry (or an unreadable table): nothing loads it.
    assert_eq!(loading(P, P, Some(P), &[]), none);
}

/// a project reached through a symlink: its link path's ancestors are read for Codex too; listing follows project links only
#[rt::test]
async fn a_project_reached_through_a_symlink() {
    let fx = Fixture::new();
    let real = join(&[&fx.workspaces, "other", "real"]);
    mkdir(&join(&[&real, "sub"]));
    let link = join(&[&fx.workspaces, "acme", "link"]);
    sync::symlink(&real, &link).unwrap();
    // Codex may resolve its layers from the link's path: a config above the LINK, not above the real dir.
    let config = |name: &str| format!("[mcp_servers.{name}]\nurl = \"http://127.0.0.1:47831/mcp\"\n");
    write(&join(&[&fx.workspaces, "acme/.codex/config.toml"]), config("lex_orq"));
    write(&join(&[&fx.workspaces, "other/.codex/config.toml"]), config("real_orq"));
    let detector = fx.detector(true, Vec::new(), None);
    let linked = detector.detect(within(&link, Some(&join(&[&link, "sub"])))).await.unwrap();
    assert_eq!(names(&linked), ["lex_orq", "real_orq"]);
    let direct = detector.detect(within(&real, None)).await.unwrap();
    assert_eq!(names(&direct), ["real_orq"], "the real path alone: its own ancestors only");
    // The all-projects listing follows a project's own link, never a workspace's.
    let workspace_link = join(&[&fx.workspaces, "wslink"]);
    sync::symlink(&join(&[&fx.workspaces, "other"]), &workspace_link).unwrap();
    let listed = list_project_dirs(&fx.workspaces).await;
    assert!(listed.contains(&link));
    assert!(!listed.iter().any(|path| path.starts_with(&workspace_link)));
}

/// Not in the TS suite: a Codex project server names the homes that trust its directory (by the key as written or its real path), and an
/// unparsable config is logged by path only.
#[rt::test]
async fn a_codex_project_server_names_the_homes_that_load_it() {
    let fx = Fixture::new();
    let real = sync::realpath(fx.root.path()).unwrap();
    let account = join(&[&real, "accounts/codex/acc/home"]);
    let link = join(&[&real, "linked"]);
    sync::symlink(&fx.project, &link).unwrap();
    // The system home trusts the project through a symlink; the account does not trust it.
    write(&join(&[&fx.homes.codex_home, "config.toml"]), format!("[projects.\"{link}\"]\ntrust_level = \"trusted\"\n"));
    write(&join(&[&account, "config.toml"]), format!("[projects.\"{}\"]\ntrust_level = \"untrusted\"\n", fx.project));
    mkdir(&join(&[&fx.project, ".git"]));
    write(&join(&[&fx.project, ".codex/config.toml"]), format!("[mcp_servers.pc]\nurl = \"{LOOPBACK}\"\n[mcp_servers.orquester]\ncommand = \"x\"\n"));
    write(&join(&[&fx.project, ".mcp.json"]), format!("{{ {BEARER}"));
    let logs = Rc::new(Lines::default());
    let accounts = vec![(AgentProfileAgentId::Codex, DaemonMcpAccountHome { id: "acc".into(), home: account })];
    let servers = fx.detector(false, accounts, Some(logs.clone())).detect(within(&fx.project, None)).await.unwrap();
    let expected = format!(
        r#"[{{"agent":"codex","home":"system","scope":"project","projectPath":"{}","name":"pc","reason":"url","loadedByHomes":["system"]}}]"#,
        fx.project
    );
    assert_eq!(rt::json::stringify(&servers), expected, "a Codex server only named `orquester` is left alone");
    let skipped = format!("daemon-pointing MCP scan: {}/.mcp.json could not be parsed (SyntaxError); skipped.", fx.project);
    assert_eq!(*logs.0.borrow(), [skipped]);
}
