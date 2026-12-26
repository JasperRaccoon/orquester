//! OpenCode session-tool isolation on a SHARED server (design 2026-10-14 §1.2): thread A's model is never offered thread B's tools, and a
//! subagent is offered none.
//!
//! The check below is OpenCode's own, transcribed from the 1.18.34 bundle (`opencode.exe`, the strings around `Permission.disabled`): a
//! tool is dropped from a step when the LAST rule of `merge(agent.permission, session.permission)` whose `permission` wildcard-matches the
//! tool id is a `"*"`-pattern deny; `Wildcard.match` escapes the pattern, maps `*`→`.*` and `?`→`.`, and anchors it. An MCP tool's id is
//! `<server>_<tool>`, each part sanitised to `[a-zA-Z0-9_-]`. A task subagent's session is created with only its parent's DENY rules (and
//! `external_directory`).
use super::super::ruleset::build_open_code_permission_rules;
use super::*;
use orq_agent_host_session_tools_2::agent_host::session_tools::mention_hint::SESSION_MENTION_HINT;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_mcp_catalog_1::mcp::catalog::contract::Audience;
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::{Regex, re};
use std::collections::BTreeSet;

/// OpenCode's `Wildcard.match` (1.18.34).
fn wildcard_match(text: &str, pattern: &str) -> bool {
    let mut source = re!(r"[.+^${}()|[\]\\]", "g").replace(pattern, r"\$&").replace('*', ".*").replace('?', ".");
    if let Some(head) = source.strip_suffix(" .*") {
        source = format!("{head}( .*)?");
    }
    Regex::new(&format!("^{source}$"), "s").unwrap().test(text)
}

/// The last rule whose `permission` matches.
fn last_matching<'a>(ruleset: &'a [OpenCodePermissionRule], permission: &str) -> Option<&'a OpenCodePermissionRule> {
    ruleset.iter().rev().find(|rule| wildcard_match(permission, &rule.permission))
}

/// OpenCode's `Permission.disabled` (1.18.34): the tool ids a step is NOT offered.
fn disabled(tools: &[String], ruleset: &[OpenCodePermissionRule]) -> BTreeSet<String> {
    let edits = ["edit", "write", "apply_patch"];
    let mcp_reads = ["list_mcp_resources", "list_mcp_resource_templates", "read_mcp_resource"];
    let is_disabled = |tool: &&String| {
        let tool = tool.as_str();
        let permission = if edits.contains(&tool) {
            "edit"
        } else if mcp_reads.contains(&tool) {
            "read"
        } else {
            tool
        };
        last_matching(ruleset, permission).is_some_and(|last| last.pattern == "*" && last.action == OpenCodePermissionAction::Deny)
    };
    tools.iter().filter(is_disabled).cloned().collect()
}

/// The name `docs/orquester-mcp.md` suggests for the external `/mcp` inside a chat-capable CLI.
const SUGGESTED_EXTERNAL_NAME: &str = "orquester_remote";

/// OpenCode's MCP tool id: `<server>_<tool>`, each sanitised.
fn tool_id(server: &str, tool: &str) -> String {
    let sanitised = |name: &str| re!("[^a-zA-Z0-9_-]", "g").replace(name, "_");
    format!("{}_{}", sanitised(server), sanitised(tool))
}

/// `[...AGENT_RULES, ...session]`: the agent's own rules, as OpenCode's defaults have them (everything allowed), then the session's.
fn with_agent_rules(session: &[OpenCodePermissionRule]) -> OpenCodePermissionRuleset {
    [&[OpenCodePermissionRule::new("*", "*", OpenCodePermissionAction::Allow)], session].concat()
}

/// What a task subagent's session inherits from its parent (1.18.34's task tool).
fn inherited_by_subagent(parent: &[OpenCodePermissionRule]) -> OpenCodePermissionRuleset {
    let inherits = |rule: &&OpenCodePermissionRule| rule.permission == "external_directory" || rule.action == OpenCodePermissionAction::Deny;
    parent.iter().filter(inherits).cloned().collect()
}

fn set(tools: &[String]) -> BTreeSet<String> {
    tools.iter().cloned().collect()
}

/// the server name is fixed-width, stable and the thread's own
#[test]
fn server_name_is_fixed_width_stable_and_own() {
    let a = open_code_session_tools_server_name("thread-a");
    assert!(re!("^orquester-[0-9a-f]{16}$").test(&a), "{a}");
    assert_eq!(open_code_session_tools_server_name("thread-a"), a);
    assert_ne!(open_code_session_tools_server_name("thread-b"), a);
}

/// thread A is offered its own tools and never thread B's (approval-required, full-access)
#[test]
fn thread_is_offered_its_own_tools_and_never_anothers() {
    for mode in [RuntimeMode::ApprovalRequired, RuntimeMode::FullAccess] {
        let server_a = open_code_session_tools_server_name("thread-a");
        let server_b = open_code_session_tools_server_name("thread-b");
        let tools = [
            tool_id(&server_a, "echo"),
            tool_id(&server_a, "task_status"),
            tool_id(&server_b, "echo"),
            tool_id(&server_b, "task_status"),
            "bash".into(),
            "read".into(),
        ];
        let isolation = SessionToolIsolation { isolate: true, own: Some(&server_a), deny: &[] };
        let session_a = with_session_tool_rules(build_open_code_permission_rules(mode), isolation);
        let hidden_from_a = disabled(&tools, &with_agent_rules(&session_a));
        assert_eq!(hidden_from_a, set(&[tool_id(&server_b, "echo"), tool_id(&server_b, "task_status")]), "{mode:?}");

        // A's own tools resolve to an allow: pre-approved, never asked about.
        let rules = with_agent_rules(&session_a);
        let own_rule = last_matching(&rules, &tool_id(&server_a, "echo"));
        assert_eq!(own_rule.map(|rule| rule.action), Some(OpenCodePermissionAction::Allow));

        // A's subagent inherits only the deny: it is offered no session tool at all.
        let hidden_from_child = disabled(&tools, &with_agent_rules(&inherited_by_subagent(&session_a)));
        assert!(hidden_from_child.contains(&tool_id(&server_a, "echo")));
        assert!(hidden_from_child.contains(&tool_id(&server_b, "echo")));
        assert!(!hidden_from_child.contains("bash"), "the subagent's other tools are untouched");
    }
}

/// every tool of a denied server is dropped, its own tools kept (§12.1)
#[test]
fn every_tool_of_a_denied_server_is_dropped() {
    let own = open_code_session_tools_server_name("thread-a");
    let deny = ["orquester".to_owned(), "remote.api".to_owned()];
    let isolation = SessionToolIsolation { isolate: true, own: Some(&own), deny: &deny };
    let session = with_session_tool_rules(build_open_code_permission_rules(RuntimeMode::FullAccess), isolation);
    let tools = [
        tool_id(&own, "echo"),
        tool_id("orquester", "send_message"),
        tool_id("remote_api", "list"),
        tool_id("github", "issue"),
        "bash".into(),
    ];
    let hidden = disabled(&tools, &with_agent_rules(&session));
    assert_eq!(hidden, set(&[tool_id("orquester", "send_message"), tool_id("remote_api", "list")]));
    // The denials come last, so nothing above re-allows them.
    let last: Vec<_> = session[session.len() - 2..].iter().map(|rule| (rule.permission.as_str(), rule.action)).collect();
    assert_eq!(last, [("orquester_*", OpenCodePermissionAction::Deny), ("remote_api_*", OpenCodePermissionAction::Deny)]);
}

/// a thread whose own grant failed is still kept off every co-tenant's tools
#[test]
fn thread_whose_grant_failed_is_kept_off_co_tenants() {
    let server_a = open_code_session_tools_server_name("thread-a");
    let tools = [tool_id(&server_a, "echo"), "bash".into()];
    let isolation = SessionToolIsolation { isolate: true, ..Default::default() };
    let session_c = with_session_tool_rules(build_open_code_permission_rules(RuntimeMode::FullAccess), isolation);
    assert_eq!(disabled(&tools, &with_agent_rules(&session_c)), set(&[tool_id(&server_a, "echo")]));
}

/// the external /mcp under the name docs/orquester-mcp.md suggests keeps every tool
#[test]
fn external_mcp_under_the_suggested_name_keeps_every_tool() {
    let server_a = open_code_session_tools_server_name("thread-a");
    let isolation = SessionToolIsolation { isolate: true, own: Some(&server_a), deny: &[] };
    let session = with_session_tool_rules(build_open_code_permission_rules(RuntimeMode::FullAccess), isolation);
    let catalog = catalog_for(Audience::External);
    assert!(!catalog.is_empty());
    let hidden = |server: &str| {
        let tools: Vec<String> = catalog.iter().map(|tool| tool_id(server, &tool.name)).collect();
        disabled(&tools, &with_agent_rules(&session))
    };
    // The suggested name, and the guide's own `orquester`, can never meet the deny's literal `orquester-` prefix.
    assert_eq!(hidden(SUGGESTED_EXTERNAL_NAME), set(&[]));
    assert_eq!(hidden("orquester"), set(&[]));
    // Why the guide does not suggest `orquester-remote`: the deny's 16 `?` can land on a `_` inside such a server's tool names (documented
    // limitation).
    assert!(!hidden("orquester-remote").is_empty());
}

/// a turn that refers to another chat gets Orquester's hint after the block in its system, only while search_sessions is advertised
#[test]
fn turn_naming_another_chat_gets_the_hint_while_search_sessions_is_advertised() {
    let launch = |name: &str| OpenCodeSessionToolsLaunch {
        server_name: "orquester-0123456789abcdef".into(),
        url: "u".into(),
        authorization: "Bearer x".into(),
        instructions: "## Orquester".into(),
        deny: None,
        names: Some(IndexSet::from([name.to_owned()])),
        revoke: Rc::new(|| {}),
        bridge: None,
    };
    let system = |name: &str, text: &str| with_session_tool_instructions("RUNTIME", Some(&launch(name)), text);
    let hinted = format!("RUNTIME\n\n## Orquester\n\n{SESSION_MENTION_HINT}");
    assert_eq!(system("search_sessions", "the other chat already fixed it"), hinted);
    assert_eq!(system("search_sessions", "Fix the chat composer"), "RUNTIME\n\n## Orquester");
    assert_eq!(system("send_message", "the other chat already fixed it"), "RUNTIME\n\n## Orquester");
}

/// Not in the TS suite: an overlapping name takes the deny rule only when its disconnect failed, and the host is told.
#[rt::test]
async fn overlapping_denial_is_ruled_only_when_its_disconnect_failed() {
    for (disconnect_status, expected, warnings) in [(200, vec!["other"], 0), (500, vec!["git", "other"], 1)] {
        let fetch_impl = rt::fetch::fetch_fn(move |url: String, _| async move {
            if url.contains("/disconnect") {
                return rt::fetch::Response::from_json(&json!(true), disconnect_status);
            }
            rt::fetch::Response::from_json(&json!({ "git": {}, "git_hub": {}, "other": {} }), 200)
        });
        let client = OpenCodeClient::new(super::super::http::OpenCodeClientOptions {
            base_url: "http://opencode.test".to_owned(),
            directory: "/repo".to_owned(),
            fetch_impl: Some(fetch_impl),
            ..Default::default()
        });
        let warned = std::cell::Cell::new(0);
        let warn = |_: &str, detail: Option<&Value>| {
            assert_eq!(detail, Some(&json!({ "name": "git" })));
            warned.set(warned.get() + 1);
        };
        let deny = ["git", "", "other", "git"].map(str::to_owned);
        assert_eq!(resolve_open_code_denials(&client, &deny, Some(&warn)).await, expected);
        assert_eq!(warned.get(), warnings);
    }
}
