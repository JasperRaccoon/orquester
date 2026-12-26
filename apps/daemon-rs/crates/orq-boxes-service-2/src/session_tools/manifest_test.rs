//! Port of apps/daemon/src/session-tools/manifest.test.ts
//!
//! The per-thread manifest (unified MCP design 2026-10-15 §9.4, §12.1, spec §14.2.5): every chat tool (none always-Admin for a workflow-owned
//! chat), the instruction block, and the deny list per thread (agent, account home, project).
use super::*;
use orq_api_5::api_pkg::{AdminFamily, AgentProfileAgentId, DaemonPointingReason};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    ApprovalPreview, Audience, OrquesterTool, PerCall, READ_ONLY, ScopeClaim, ToolArgs, ToolResultKind, ToolRunResult, ToolSpec, define_tool,
};
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::re;
use serde_json::Map;
use zod::z;

fn tool(name: &'static str, toolset: ToolsetId, tier: PerCall<ToolArgs, Tier>) -> AnyOrquesterTool {
    let needs_approval = tier.fixed().is_none_or(|tier| *tier == Tier::Admin);
    let spec = ToolSpec {
        name: name.into(),
        title: name.into(),
        description: name.into(),
        input: z::shape([("x", z::string().optional())]),
        audiences: vec![Audience::Chat],
        toolset,
        tier,
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let tool = OrquesterTool::<ToolArgs>::new(spec, |_, _| async { Ok(ScopeClaim::default()) }, |_, _| async { Ok(ToolRunResult::from(Map::new())) });
    if !needs_approval {
        return define_tool(tool);
    }
    define_tool(tool.with_admin_family(AdminFamily::Workflows).with_approval(move |_, _| async move {
        Ok(ApprovalPreview { title: name.into(), scope_label: name.into(), ..Default::default() })
    }))
}

fn small_catalog() -> Vec<AnyOrquesterTool> {
    vec![
        tool("list_sessions", ToolsetId::Core, Tier::Read.into()),
        tool("list_workflows", ToolsetId::Reads, Tier::Read.into()),
        tool("update_todos", ToolsetId::Notes, Tier::Act.into()),
        tool("create_workflow", ToolsetId::WorkflowAuthoring, Tier::Admin.into()),
        tool("update_saved_prompts", ToolsetId::Notes, PerCall::by(|args: &ToolArgs, _| if args.contains_key("x") { Tier::Admin } else { Tier::Act })),
    ]
}
fn chat_catalog() -> Vec<AnyOrquesterTool> {
    catalog_for(Audience::Chat).to_vec()
}

fn thread() -> ManifestThread {
    ManifestThread { project_paths: vec!["/w/acme/api".into()], ..ManifestThread::new(AgentAdapterId::Claude, "acct-1") }
}
fn owned_thread() -> ManifestThread {
    ManifestThread { workflow_owned: true, ..thread() }
}

fn server(name: &str) -> DaemonPointingServer {
    DaemonPointingServer {
        agent: AgentProfileAgentId::Claude,
        home: "acct-1".into(),
        scope: DaemonPointingScope::User,
        name: name.into(),
        reason: DaemonPointingReason::Bearer,
        ..Default::default()
    }
}
fn in_home(name: &str, home: &str) -> DaemonPointingServer {
    DaemonPointingServer { home: home.into(), ..server(name) }
}
fn in_project(name: &str, path: &str) -> DaemonPointingServer {
    DaemonPointingServer { scope: DaemonPointingScope::Project, project_path: Some(path.into()), ..server(name) }
}
fn of_codex(server: DaemonPointingServer) -> DaemonPointingServer {
    DaemonPointingServer { agent: AgentProfileAgentId::Codex, ..server }
}

fn denials(thread: ManifestThread, servers: &[DaemonPointingServer]) -> Vec<String> {
    build_session_tools_manifest(&ManifestInput { daemon_pointing: servers.to_vec(), ..ManifestInput::new(thread, vec![]) }).deny
}

/// deny: the thread's agent, in its own account home or its project — exactly what its CLI loads
#[test]
fn deny_exactly_what_the_cli_loads() {
    let servers = [
        server("orquester_remote"),
        in_home("other_home", "acct-2"),
        of_codex(server("codex_one")),
        in_project("here", "/w/acme/api/"),
        in_project("elsewhere", "/w/acme/web"),
        DaemonPointingServer { reason: DaemonPointingReason::Name, ..server("orquester") },
        DaemonPointingServer { reason: DaemonPointingReason::Url, ..server("orquester_remote") },
    ];
    assert_eq!(denials(thread(), &servers), ["here", "orquester", "orquester_remote"]);
    assert_eq!(denials(ManifestThread { home: "system".into(), ..thread() }, &[in_home("sys", "system")]), ["sys"]);
    // A thread bound to no project matches no project-level server.
    assert!(denials(ManifestThread { project_paths: vec![], ..thread() }, &[in_project("here", "/w/acme/api")]).is_empty());
    // The canonical spelling counts too.
    let linked = ManifestThread { project_paths: vec!["/w/acme/api-link".into(), "/w/acme/api".into()], ..thread() };
    assert_eq!(denials(linked, &[in_project("p", "/w/acme/api")]), ["p"]);
}

/// deny: a chat in a directory inside its project — the configs from the root down to its cwd, never a sibling's or a deeper one's
#[test]
fn deny_from_the_root_down_to_the_cwd() {
    let servers = [
        in_project("root", "/w/acme/api"),
        in_project("on_the_way", "/w/acme/api/packages"),
        in_project("at_cwd", "/w/acme/api/packages/app/"),
        in_project("deeper", "/w/acme/api/packages/app/src"),
        in_project("sibling", "/w/acme/api/docs"),
        in_project("outside", "/w/acme"),
        in_project("other_project", "/w/acme/web"),
    ];
    // An ancestor of the project counts (Codex reads from its project root: the git root, maybe above).
    let inside = ManifestThread { cwd_paths: vec!["/w/acme/api/packages/app".into()], ..thread() };
    assert_eq!(denials(inside, &servers), ["at_cwd", "on_the_way", "outside", "root"]);
    assert_eq!(denials(thread(), &servers), ["outside", "root"], "at the project root: the root's and its ancestors'");
}

/// deny: a Codex project server in every home — trust (`loadedByHomes`) is display only
#[test]
fn deny_a_codex_project_server_in_every_home() {
    for loaded_by_homes in [Some(vec!["acct-1".to_string()]), Some(vec![]), None] {
        let codex = DaemonPointingServer { home: "system".into(), loaded_by_homes, ..of_codex(in_project("proj", "/w/acme/api")) };
        let thread = ManifestThread { agent_id: AgentAdapterId::Codex, home: "system".into(), ..thread() };
        assert_eq!(denials(thread, &[codex]), ["proj"]);
    }
}

/// deny: a chat whose cwd or project leaves its bounds — every server of its agent known anywhere
#[test]
fn deny_every_known_server_out_of_bounds() {
    let servers = [in_home("other_home", "acct-2"), in_project("other_project", "/w/acme/web"), of_codex(server("codex_one"))];
    let out_of_bounds = ManifestThread { deny_every_known: true, ..thread() };
    assert_eq!(denials(out_of_bounds, &servers), ["other_home", "other_project"], "its own agent's only");
    assert!(denials(thread(), &servers).is_empty());
}

/// deny: a server every home of the agent loads (Grok's inherited ~/.claude.json, allHomes) is denied in an account home too
#[test]
fn deny_a_server_every_home_loads() {
    let grok = |name: &str| DaemonPointingServer { agent: AgentProfileAgentId::Grok, ..in_home(name, "system") };
    let inherited = DaemonPointingServer { all_homes: Some(true), ..grok("claude_inherited") };
    let both = [inherited.clone(), grok("grok_system_only")];
    let in_home = |agent_id, home: &str| ManifestThread { agent_id, home: home.into(), ..thread() };
    assert_eq!(denials(in_home(AgentAdapterId::Grok, "acct-g"), &both), ["claude_inherited"]);
    assert_eq!(denials(in_home(AgentAdapterId::Grok, "system"), &both), ["claude_inherited", "grok_system_only"]);
    assert!(denials(in_home(AgentAdapterId::Claude, "acct-g"), &[inherited]).is_empty(), "only the agent it is reported under");
}

/// the manifest: tools, the composed block and the deny list; no legacy toolsets field
#[test]
fn the_manifest_has_tools_block_and_deny_list() {
    let normal = build_session_tools_manifest(&ManifestInput::new(thread(), small_catalog()));
    assert_eq!(normal.tools, ["list_sessions", "list_workflows", "update_todos", "create_workflow", "update_saved_prompts"]);
    let owned = ManifestInput { daemon_pointing: vec![server("orquester_remote")], ..ManifestInput::new(owned_thread(), small_catalog()) };
    let manifest = build_session_tools_manifest(&owned);
    assert_eq!(manifest.tools, ["list_sessions", "list_workflows", "update_todos", "update_saved_prompts"]);
    assert_eq!(manifest.deny, ["orquester_remote"]);
    assert_eq!(manifest.toolsets, None);
    assert!(manifest.instructions.contains("automated workflow"));
    assert!(re!(r"approval.*not available").test(&manifest.instructions));
}

// Knowledge Graph plugin: the `knowledge` toolset's gating and the knowledge line

const USER_KNOWLEDGE: [&str; 8] = [
    "knowledge_search",
    "knowledge_get",
    "knowledge_save",
    "knowledge_update",
    "knowledge_delete",
    "knowledge_merge",
    "knowledge_collections",
    "knowledge_insights",
];
const WORKER_KNOWLEDGE: [&str; 2] = ["knowledge_worker_next_task", "knowledge_worker_submit"];

fn names_knowledge(instructions: &str) -> bool {
    re!(r"\nKnowledge: .*knowledge_search").test(instructions)
}
fn mentions_knowledge(instructions: &str) -> bool {
    re!(r"Knowledge:|knowledge_search").test(instructions)
}
fn knowledge() -> ManifestKnowledge {
    ManifestKnowledge { enabled: true, worker: false, searchable: true, visible_collection_names: vec!["SEO".into(), "Ads".into()], graphs: None }
}
fn blind(knowledge: ManifestKnowledge) -> ManifestKnowledge {
    ManifestKnowledge { searchable: false, visible_collection_names: vec![], ..knowledge }
}
fn knowledge_of(tools: &[String]) -> Vec<&str> {
    tools.iter().map(String::as_str).filter(|name| name.starts_with("knowledge_")).collect()
}
fn has(manifest: &SessionToolsManifest, name: &str) -> bool {
    manifest.tools.iter().any(|tool| tool == name)
}

/// knowledge gating matrix: plugin off/on × Global / profile with collections / profile without × worker / not
#[test]
fn knowledge_gating_matrix() {
    let chat = chat_catalog();
    let input = |thread: ManifestThread| ManifestInput::new(thread, chat.clone());
    let build = |knowledge: Option<ManifestKnowledge>| build_session_tools_manifest(&ManifestInput { knowledge, ..input(thread()) });

    // Plugin off (unwired, or off): no knowledge tool, no line, whatever the chat sees.
    let off = ManifestKnowledge { enabled: false, ..knowledge() };
    for k in [None, Some(off.clone()), Some(blind(off.clone()))] {
        let manifest = build(k);
        assert!(knowledge_of(&manifest.tools).is_empty());
        assert!(!mentions_knowledge(&manifest.instructions));
    }
    // On, Global (every collection) and a profile ticking collections: the four user tools, the line naming them.
    for names in [vec!["SEO", "Ads", "SaaS"], vec!["SEO"]] {
        let seen = names.iter().map(|name| name.to_string()).collect();
        let manifest = build(Some(ManifestKnowledge { visible_collection_names: seen, ..knowledge() }));
        assert_eq!(knowledge_of(&manifest.tools), USER_KNOWLEDGE);
        assert!(names_knowledge(&manifest.instructions));
        for name in names {
            assert!(manifest.instructions.contains(name), "{name}");
        }
    }
    // On, Global with no collection yet (Unfiled entries only): search stays, no line to write.
    let unfiled_only = build(Some(ManifestKnowledge { visible_collection_names: vec![], ..knowledge() }));
    assert_eq!(knowledge_of(&unfiled_only.tools), USER_KNOWLEDGE);
    assert!(!names_knowledge(&unfiled_only.instructions));
    // On, a profile with none ticked (or only deleted ones): save and collections, no search/get, no line.
    let none_ticked = build(Some(blind(knowledge())));
    assert_eq!(knowledge_of(&none_ticked.tools), ["knowledge_save", "knowledge_collections"]);
    assert!(!mentions_knowledge(&none_ticked.instructions));
    // A non-worker never gets the worker tools.
    for k in [knowledge(), ManifestKnowledge { searchable: false, ..knowledge() }, off.clone()] {
        let manifest = build(Some(k));
        for name in WORKER_KNOWLEDGE {
            assert!(!has(&manifest, name), "{name}");
        }
    }
    // A worker gets ONLY the two worker tools and its own short block: on or off, whatever it "sees".
    let worker = |knowledge: ManifestKnowledge| ManifestKnowledge { worker: true, ..knowledge };
    for k in [worker(knowledge()), worker(blind(knowledge())), worker(off)] {
        for thread in [thread(), owned_thread()] {
            let manifest = build_session_tools_manifest(&ManifestInput { knowledge: Some(k.clone()), ..input(thread) });
            assert_eq!(manifest.tools, WORKER_KNOWLEDGE);
            assert_eq!(re!(r"\b[a-z]+(?:_[a-z]+)+\b", "g").match_strs(&manifest.instructions), WORKER_KNOWLEDGE);
            assert!(manifest.instructions.len() <= 256);
            assert!(manifest.deny.is_empty());
        }
    }
    // Boxes and knowledge gate independently.
    let without = build(None);
    let both = build_session_tools_manifest(&ManifestInput { boxes_available: true, knowledge: Some(knowledge()), ..input(thread()) });
    let owned_renting = build_session_tools_manifest(&ManifestInput { boxes_available: true, ..input(owned_thread()) });
    for name in ["create_box", "box_exec", "destroy_box"] {
        assert!(!has(&without, name), "{name}: unavailable without a box backend");
        assert!(has(&both, name), "{name}");
        assert!(has(&owned_renting, name), "{name}: a workflow-owned chat may rent a box");
    }
    // A chat already in a box may borrow logins even while no box can be rented; that is all it gains.
    let in_box = build_session_tools_manifest(&input(ManifestThread { in_box: true, ..thread() }));
    let mut gained: Vec<&String> = in_box.tools.iter().filter(|name| !without.tools.contains(name)).collect();
    gained.sort();
    assert_eq!(gained, ["box_lend_accounts", "box_return_accounts", "list_boxes"]);
    assert!(has(&both, "box_lend_accounts"));
    assert!(!has(&without, "box_lend_accounts"));
    assert!(!in_box.instructions.contains("create_box"));
    // The block names create_box exactly where it is advertised.
    assert!(!without.instructions.contains("create_box"));
    assert!(both.instructions.contains("create_box"));
    assert!(owned_renting.instructions.contains("create_box"));
}

/// knowledge: a workflow-owned chat keeps its tools and receives approval and collection guidance
#[test]
fn a_workflow_owned_chat_keeps_its_knowledge() {
    let seen = ManifestKnowledge { visible_collection_names: (0..100).map(|i| format!("Collection {i}")).collect(), ..knowledge() };
    let manifest = build_session_tools_manifest(&ManifestInput { knowledge: Some(seen), ..ManifestInput::new(owned_thread(), chat_catalog()) });
    assert_eq!(knowledge_of(&manifest.tools), USER_KNOWLEDGE);
    assert!(manifest.instructions.contains("automated workflow"));
    assert!(re!(r"approval.*not available").test(&manifest.instructions));
    assert!(names_knowledge(&manifest.instructions));
}

fn lines_naming<'a>(manifest: &'a SessionToolsManifest, name: &str) -> Vec<&'a str> {
    manifest.instructions.split('\n').filter(|line| line.contains(name)).collect()
}

/// GPT Image: generate_image and its instruction line only while images are available
#[test]
fn images_only_while_available() {
    let input = |thread| ManifestInput::new(thread, chat_catalog());
    let off = build_session_tools_manifest(&ManifestInput { devices_available: true, ..input(thread()) });
    let on = build_session_tools_manifest(&ManifestInput { images_available: true, ..input(thread()) });
    let owned = build_session_tools_manifest(&ManifestInput { images_available: true, ..input(owned_thread()) });
    assert!(!has(&off, "generate_image"));
    assert!(!off.instructions.contains("generate_image"));
    assert!(has(&on, "generate_image"));
    assert!(has(&owned, "generate_image"), "it is not Admin, so a workflow-owned chat keeps it");
    assert_eq!(lines_naming(&on, "generate_image").len(), 1);
    // Gated independently of the device tools.
    assert!(!has(&on, "list_devices"));
}

/// devices: the device tools and their instruction line only while devices are available
#[test]
fn devices_only_while_available() {
    let input = |thread| ManifestInput::new(thread, chat_catalog());
    let off = build_session_tools_manifest(&input(thread()));
    let on = build_session_tools_manifest(&ManifestInput { devices_available: true, ..input(thread()) });
    let owned = build_session_tools_manifest(&ManifestInput { devices_available: true, ..input(owned_thread()) });
    for name in ["list_devices", "open_device", "device_action", "device_install", "device_forward_port", "close_device"] {
        assert!(!has(&off, name), "{name}: not advertised while devices are unavailable");
        assert!(has(&on, name), "{name}");
        assert!(has(&owned, name), "{name}: none is Admin, so a workflow-owned chat keeps it");
    }
    assert!(!off.instructions.contains("list_devices"));
    assert!(owned.instructions.contains("list_devices"));
    let device_lines = lines_naming(&on, "list_devices");
    assert_eq!(device_lines.len(), 1, "devices add one instruction line");
    for name in ["list_devices", "open_device", "device_action"] {
        assert!(device_lines[0].contains(name), "{name}");
    }
    assert!(device_lines[0].len() <= 160, "documented Devices guidance budget");
    // Gated independently of the box tools.
    assert!(!has(&on, "create_box"));
}

/// machines: list_machines and its one instruction line only while a machine is visible to agents
#[test]
fn machines_only_while_visible() {
    let input = |thread| ManifestInput::new(thread, chat_catalog());
    let off = build_session_tools_manifest(&ManifestInput { boxes_available: true, devices_available: true, ..input(thread()) });
    let on = build_session_tools_manifest(&ManifestInput { machines_available: true, ..input(owned_thread()) });
    assert!(!has(&off, "list_machines"));
    assert!(!off.instructions.contains("list_machines"));
    assert!(has(&on, "list_machines"), "it is Read, so a workflow-owned chat keeps it");
    assert_eq!(lines_naming(&on, "list_machines").len(), 1);
}
