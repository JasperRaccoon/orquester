//! Port of apps/daemon/src/agent-host/adapters/claude/launch.test.ts
//!
//! The §4.4 permission-mode table (Claude's column, every row), the §4.3 decision mapping (every row), and the model/version gate of §3.2 and
//! §10.
use super::*;
use claude_sdk::{
    CanUseTool, EffortLevel, HookCallbackOptions, HookEvent, McpSdkServerConfigWithInstance, Options, PermissionMode, SdkMcpInstance,
    can_use_tool,
};
use orq_adapter_claude_2::agent_host::adapters::claude::launch::{
    BuildClaudeProbeOptionsInput, BuildClaudeQueryOptionsInput, BuiltClaudeQueryOptions, ClaudeQueryProfile, build_claude_probe_options,
    build_claude_query_options,
};
use orq_adapter_claude_2::agent_host::adapters::claude::models::{
    FALLBACK_CLAUDE_MODELS, meets_minimum_claude_version, parse_claude_version, resolve_boolean_option, resolve_effort_level,
    to_provider_models,
};
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{
    ClaudeProfileLaunch, ClaudeProfileLaunchFiles, claude_profile_launch_files,
};
use orq_adapter_claude_2::agent_host::adapters::claude::session_tools::ClaudeSessionToolsLaunch;
use orq_agent_host_session_tools_2::agent_host::session_tools::mention_hint::SESSION_MENTION_HINT;
use orq_api_agent_chat_13::api_pkg::agent_chat::{APPROVAL_FEEDBACK_MAX_CHARS, ModelSelection, ProviderModel, RuntimeMode};
use rt::abort::AbortController;
use rt::{Env, json};
use serde_json::json;
use std::rc::Rc;

/// the default row is named after the model it resolves to
#[test]
fn the_default_row_is_named_after_the_model_it_resolves_to() {
    let named = to_provider_models(&json!([
        { "value": "default", "resolvedModel": "claude-opus-5[1m]", "displayName": "Default (recommended)" },
        { "value": "claude-opus-5[1m]", "displayName": "Opus (1M context)" },
        { "value": "sonnet", "resolvedModel": "claude-sonnet-5", "displayName": "Sonnet" },
    ]));
    assert_eq!(named[0].slug, "default", "the launch still sends the CLI's own choice");
    assert!(named[0].name.contains("Opus (1M context)"));
    // No sibling lists the resolved id: the id itself is better than nothing.
    let bare = to_provider_models(&json!([
        { "value": "default", "resolvedModel": "claude-opus-4-8[1m]", "displayName": "Default (recommended)" },
    ]));
    assert!(bare[0].name.contains("claude-opus-4-8[1m]"));
}

fn noop_can_use_tool() -> CanUseTool {
    can_use_tool(|_, _, _| async { Ok(Some(PermissionResult::allow(json!({})))) })
}

fn models() -> Vec<ProviderModel> {
    to_provider_models(&json!([
        {
            "value": "default",
            "resolvedModel": "claude-opus-4-8[1m]",
            "displayName": "Default (recommended)",
            "supportsEffort": true,
            "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"],
            "supportsAdaptiveThinking": true,
            "supportsFastMode": true,
            "supportsAutoMode": true,
        },
        {
            "value": "sonnet",
            "resolvedModel": "claude-sonnet-5",
            "displayName": "Sonnet",
            "supportsEffort": true,
            "supportedEffortLevels": ["low", "medium", "high", "xhigh", "max"],
            "supportsAdaptiveThinking": true,
            "supportsAutoMode": true,
        },
        { "value": "haiku", "resolvedModel": "claude-haiku-4-5-20251001", "displayName": "Haiku" },
    ]))
}
fn model(slug: &str) -> ProviderModel {
    models().into_iter().find(|entry| entry.slug == slug).unwrap()
}
fn fallback_model(slug: &str) -> &'static ProviderModel {
    FALLBACK_CLAUDE_MODELS.iter().find(|entry| entry.slug == slug).unwrap()
}
fn selection(value: Value) -> ModelSelection {
    json::from_value(value).unwrap()
}
fn env_of(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

const SESSION_ID: &str = "11111111-2222-3333-4444-555555555555";
/// The arguments every launch here shares; a test changes the ones it is about.
fn input(runtime_mode: RuntimeMode, env: &[(&str, &str)]) -> BuildClaudeQueryOptionsInput {
    let mut input = BuildClaudeQueryOptionsInput::new(
        "/work/project",
        "/usr/local/bin/claude",
        env_of(env),
        runtime_mode,
        models(),
        "/appdir/threads/t1/attachments",
        noop_can_use_tool(),
    );
    input.session_id = Some(SESSION_ID.into());
    input
}
const ACCOUNT_ENV: [(&str, &str); 3] = [("PATH", "/usr/bin"), ("HOME", "/home/orq"), ("CLAUDE_CONFIG_DIR", "/homes/acc/home")];
fn build(runtime_mode: RuntimeMode, model_selection: Option<Value>) -> BuiltClaudeQueryOptions {
    let mut input = input(runtime_mode, &ACCOUNT_ENV);
    input.model_selection = model_selection.map(selection);
    build_claude_query_options(input)
}
/// The options as the TypeScript object, its callbacks left out; an absent one reads as `null`.
fn shown(options: &Options) -> Value {
    json::to_value(options)
}
fn doc(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().unwrap().clone()
}

// --- claude launch — §4.4 permission modes ---

/// approval-required leaves permissionMode undefined so canUseTool is the gate
#[test]
fn approval_required_leaves_permission_mode_undefined_so_can_use_tool_is_the_gate() {
    let built = build(RuntimeMode::ApprovalRequired, None);
    assert_eq!(built.options.permission_mode, None);
    assert_eq!(built.options.allow_dangerously_skip_permissions, None);
    assert_eq!(built.base_permission_mode, PermissionMode::Default);
    assert!(built.options.can_use_tool.is_some());
}

/// auto-accept-edits maps to acceptEdits
#[test]
fn auto_accept_edits_maps_to_accept_edits() {
    let built = build(RuntimeMode::AutoAcceptEdits, None);
    assert_eq!(built.options.permission_mode, Some(PermissionMode::AcceptEdits));
    assert_eq!(built.options.allow_dangerously_skip_permissions, None);
    assert_eq!(built.base_permission_mode, PermissionMode::AcceptEdits);
}

/// auto maps to auto
#[test]
fn auto_maps_to_auto() {
    let options = build(RuntimeMode::Auto, None).options;
    assert_eq!(options.permission_mode, Some(PermissionMode::Auto));
    assert_eq!(options.allow_dangerously_skip_permissions, None);
}

/// full access maps to bypassPermissions plus the dangerous flag
#[test]
fn full_access_maps_to_bypass_permissions_plus_the_dangerous_flag() {
    let options = build(RuntimeMode::FullAccess, None).options;
    assert_eq!(options.permission_mode, Some(PermissionMode::BypassPermissions));
    assert_eq!(options.allow_dangerously_skip_permissions, Some(true));
}

// --- claude launch — the options object (§4.5) ---

/// sets exactly what §4.5 prescribes
#[test]
fn sets_exactly_what_4_5_prescribes() {
    let selected = json!({ "model": "sonnet", "options": [{ "id": "effort", "value": "xhigh" }] });
    let options = shown(&build(RuntimeMode::ApprovalRequired, Some(selected)).options);
    assert_eq!(options["cwd"], "/work/project");
    assert_eq!(options["model"], "sonnet");
    assert_eq!(options["pathToClaudeCodeExecutable"], "/usr/local/bin/claude");
    assert!(options["systemPrompt"].is_object());
    assert_eq!(options["systemPrompt"]["preset"], "claude_code");
    assert_eq!(options["settingSources"], json!(["user", "project", "local"]));
    assert_eq!(options["includePartialMessages"], true);
    assert_eq!(options["additionalDirectories"], json!(["/work/project", "/appdir/threads/t1/attachments"]));
    assert_eq!(options["mcpServers"], json!({}));
    assert_eq!(options["effort"], "xhigh");
    assert_eq!(options["thinking"], json!({ "type": "adaptive", "display": "summarized" }));
    assert_eq!(options["sessionId"], SESSION_ID);
    assert_eq!(options.get("resume"), None);
    // The question card renders option previews as markdown: asked for explicitly.
    assert_eq!(options["toolConfig"], json!({ "askUserQuestion": { "previewFormat": "markdown" } }));
}

/// sends resume OR sessionId, never both
#[test]
fn sends_resume_or_session_id_never_both() {
    let mut both =
        BuildClaudeQueryOptionsInput::new("/work", "/bin/claude", Env::new(), RuntimeMode::ApprovalRequired, models(), "/a", noop_can_use_tool());
    both.resume = Some("b46b654b-57bb-40e4-8c82-d3536bd06a28".into());
    both.session_id = Some(SESSION_ID.into());
    let options = build_claude_query_options(both).options;
    assert_eq!(options.resume.as_deref(), Some("b46b654b-57bb-40e4-8c82-d3536bd06a28"));
    assert_eq!(options.session_id, None);
}

/// ultracode is xhigh effort PLUS the setting
#[test]
fn ultracode_is_xhigh_effort_plus_the_setting() {
    let selected = json!({ "model": "default", "options": [{ "id": "ultracode", "value": true }, { "id": "effort", "value": "low" }] });
    let built = build(RuntimeMode::ApprovalRequired, Some(selected));
    assert_eq!(built.options.effort, Some(EffortLevel::XHigh));
    assert_eq!(built.effort, Some(EffortLevel::XHigh));
    assert_eq!(shown(&built.options)["settings"]["ultracode"], true);

    // Not offered on a model without xhigh support, so it cannot be set there.
    assert!(model("haiku").capabilities.is_none());
    let off = json!({ "model": "haiku", "options": [{ "id": "ultracode", "value": true }] });
    let off = build(RuntimeMode::ApprovalRequired, Some(off));
    assert_eq!(off.options.effort, None);
    assert_eq!(shown(&off.options)["settings"]["ultracode"], Value::Null);
}

/// gates a boolean option on the selected model's own capability
#[test]
fn gates_a_boolean_option_on_the_selected_models_own_capability() {
    // Haiku advertises no capability flags at all, so absence means "not supported", not "unknown" (fixtures README observation 15).
    let selected = json!({ "model": "haiku", "options": [{ "id": "fastMode", "value": true }, { "id": "effort", "value": "max" }] });
    let options = build(RuntimeMode::ApprovalRequired, Some(selected)).options;
    assert_eq!(options.effort, None);
    assert_eq!(shown(&options)["settings"]["fastMode"], Value::Null);
}

/// carries fastMode and thinking into settings where the model supports them
#[test]
fn carries_fast_mode_and_thinking_into_settings_where_the_model_supports_them() {
    let selected = json!({ "model": "default", "options": [{ "id": "fastMode", "value": true }, { "id": "thinking", "value": true }] });
    let options = shown(&build(RuntimeMode::ApprovalRequired, Some(selected)).options);
    let settings = &options["settings"];
    assert_eq!(settings["fastMode"], true);
    assert_eq!(settings["alwaysThinkingEnabled"], true);
    assert_eq!(settings["showThinkingSummaries"], true);
}

/// the probe's options never run a hook and never open an MCP server
#[test]
fn the_probes_options_never_run_a_hook_and_never_open_an_mcp_server() {
    let abort = AbortController::new();
    let options = build_claude_probe_options(BuildClaudeProbeOptionsInput {
        executable_path: "/bin/claude".into(),
        env: env_of(&[("PATH", "/usr/bin")]),
        cwd: None,
        abort_controller: abort.clone(),
        stderr: None,
    });
    let seen = shown(&options);
    assert_eq!(seen["persistSession"], false);
    assert_eq!(seen["settings"], json!({ "disableAllHooks": true }));
    assert_eq!(seen["allowedTools"], json!([]));
    assert_eq!(seen["mcpServers"], json!({}));
    assert_eq!(seen["strictMcpConfig"], true);
    assert_eq!(seen["env"]["ENABLE_CLAUDEAI_MCP_SERVERS"], "false");
    assert_eq!(seen["env"]["CLAUDE_CODE_AUTO_CONNECT_IDE"], "0");
    assert!(options.stderr.is_some());
    // The probe must not install the approval callback: it never runs a tool.
    assert!(options.can_use_tool.is_none());
    // It is the caller's own controller.
    let own = options.abort_controller.unwrap().signal();
    assert!(!own.aborted());
    abort.abort();
    assert!(own.aborted());
}

// --- claude decisions — §4.3, every row of the Claude column ---

fn tool_input() -> Value {
    json!({ "command": "rm -f scratch.txt" })
}
/// `permissionResultForDecision({ decision, toolName: "Bash", toolInput, … })` as the object the CLI gets.
fn decided(decision: ApprovalDecision, change: impl for<'a> FnOnce(&mut PermissionResultForDecisionInput<'a>)) -> Value {
    let tool_input = tool_input();
    let mut input = PermissionResultForDecisionInput::new(decision, "Bash", &tool_input);
    change(&mut input);
    json::to_value(&permission_result_for_decision(input))
}

/// accept allows with the original input
#[test]
fn accept_allows_with_the_original_input() {
    assert_eq!(decided(ApprovalDecision::Accept, |_| {}), json!({ "behavior": "allow", "updatedInput": tool_input() }));
}

/// acceptForSession allows and rescopes every suggestion to the session
#[test]
fn accept_for_session_allows_and_rescopes_every_suggestion_to_the_session() {
    let suggestions: Vec<PermissionUpdate> = json::from_value(json!([
        {
            "type": "addRules",
            "rules": [{ "toolName": "Bash", "ruleContent": "rm -f scratch.txt" }],
            "behavior": "allow",
            "destination": "localSettings",
        },
        { "type": "setMode", "mode": "acceptEdits", "destination": "session" },
    ]))
    .unwrap();
    let tool_input = tool_input();
    let mut input = PermissionResultForDecisionInput::new(ApprovalDecision::AcceptForSession, "Bash", &tool_input);
    input.suggestions = Some(&suggestions);
    let PermissionResult::Allow { updated_permissions, .. } = permission_result_for_decision(input) else { panic!("not allowed") };
    let updates = updated_permissions.unwrap();
    assert_eq!(updates.len(), 2);
    // Echoing `localSettings` verbatim would write a permanent rule into `.claude/settings.local.json`.
    assert!(updates.iter().all(|update| update.destination == "session"));
}

/// acceptForSession falls back to a whole-tool session rule
#[test]
fn accept_for_session_falls_back_to_a_whole_tool_session_rule() {
    // The live path for AskUserQuestion and ExitPlanMode, which arrive with no `suggestions` key at all (fixtures README observation 11).
    let whole_tool = json!({
        "behavior": "allow",
        "updatedInput": tool_input(),
        "updatedPermissions": [{ "type": "addRules", "rules": [{ "toolName": "Bash" }], "behavior": "allow", "destination": "session" }],
    });
    assert_eq!(decided(ApprovalDecision::AcceptForSession, |_| {}), whole_tool);
    assert_eq!(decided(ApprovalDecision::AcceptForSession, |input| input.suggestions = Some(&[])), whole_tool);
}

/// acceptAlways denies — Claude has no permanent grant through canUseTool
#[test]
fn accept_always_denies() {
    assert_eq!(decided(ApprovalDecision::AcceptAlways, |_| {})["behavior"], "deny");
}

/// a decline with the user's words denies with them, trimmed and capped
#[test]
fn a_decline_with_the_users_words_denies_with_them_trimmed_and_capped() {
    let feedback = decided(ApprovalDecision::Decline, |input| {
        input.redirect = true;
        input.feedback = Some("  do it in a branch  ");
    });
    assert_eq!(feedback, json!({ "behavior": "deny", "message": "do it in a branch" }));
    let words = "x".repeat(APPROVAL_FEEDBACK_MAX_CHARS + 50);
    let tool_input = tool_input();
    let mut long = PermissionResultForDecisionInput::new(ApprovalDecision::Decline, "Bash", &tool_input);
    long.feedback = Some(&words);
    let PermissionResult::Deny { message, .. } = permission_result_for_decision(long) else { panic!("not denied") };
    assert_eq!(str16::len(&message), APPROVAL_FEEDBACK_MAX_CHARS);
    // Blank words fall back to the redirect's own message.
    let blank = decided(ApprovalDecision::Decline, |input| {
        input.redirect = true;
        input.feedback = Some("   ");
    });
    assert_eq!(blank, json!({ "behavior": "deny", "message": APPROVAL_REDIRECT_MESSAGE }));
    // Never on an approval.
    assert_eq!(decided(ApprovalDecision::Accept, |input| input.feedback = Some("words"))["behavior"], "allow");
}

/// decline and cancel are two answers, not two labels
#[test]
fn decline_and_cancel_are_two_answers_not_two_labels() {
    let decline = decided(ApprovalDecision::Decline, |_| {});
    let cancel = decided(ApprovalDecision::Cancel, |_| {});
    assert_eq!(decline["behavior"], "deny");
    assert_eq!(cancel["behavior"], "deny");
    assert_ne!(decline, cancel);
}

// --- claude models and the version gate ---

/// reads the CLI version out of its banner
#[test]
fn reads_the_cli_version_out_of_its_banner() {
    assert_eq!(parse_claude_version("2.1.210 (Claude Code)").as_deref(), Some("2.1.210"));
    assert_eq!(parse_claude_version("claude 2.2.0-beta.1").as_deref(), Some("2.2.0-beta.1"));
    assert_eq!(parse_claude_version("no version here"), None);
}

/// refuses an unreadable version rather than passing it
#[test]
fn refuses_an_unreadable_version_rather_than_passing_it() {
    assert!(!meets_minimum_claude_version(None));
    assert!(!meets_minimum_claude_version(Some("2.0.999")));
    assert!(!meets_minimum_claude_version(Some("2.1.99")));
    assert!(meets_minimum_claude_version(Some("2.1.121")));
    assert!(meets_minimum_claude_version(Some("2.1.210")));
}

/// The model's option descriptor `id`, as JSON.
fn descriptor(model: &ProviderModel, id: &str) -> Option<Value> {
    let descriptors = json::to_value(model)["capabilities"]["optionDescriptors"].as_array().cloned().unwrap_or_default();
    descriptors.into_iter().find(|descriptor| descriptor["id"] == id)
}

/// builds effort descriptors from the CLI's own per-model levels
#[test]
fn builds_effort_descriptors_from_the_clis_own_per_model_levels() {
    let effort = descriptor(&model("default"), "effort").unwrap();
    assert_eq!(effort["type"], "select");
    let ids: Vec<&str> = effort["options"].as_array().unwrap().iter().filter_map(|option| option["id"].as_str()).collect();
    // xhigh and max exist, so the descriptor must never be hard-coded to low/medium/high.
    assert_eq!(ids, ["low", "medium", "high", "xhigh", "max"]);
}

/// only offers boolean descriptors the model advertises
#[test]
fn only_offers_boolean_descriptors_the_model_advertises() {
    let sonnet = model("sonnet");
    assert!(descriptor(&sonnet, "thinking").is_some());
    assert!(descriptor(&sonnet, "fastMode").is_none());
    assert!(model("haiku").capabilities.is_none());
}

/// passes the effort level through for a fallback alias with unknown capabilities
#[test]
fn passes_the_effort_level_through_for_a_fallback_alias_with_unknown_capabilities() {
    let opus = Some(fallback_model("opus"));
    let effort = selection(json!({ "model": "opus", "options": [{ "id": "effort", "value": "high" }] }));
    assert_eq!(resolve_effort_level(Some(&effort), opus), Some(EffortLevel::High));
    let thinking = selection(json!({ "model": "opus", "options": [{ "id": "thinking", "value": true }] }));
    assert_eq!(resolve_boolean_option(Some(&thinking), opus, "thinking"), Some(true));
}

/// drops an effort level the selected model does not support
#[test]
fn drops_an_effort_level_the_selected_model_does_not_support() {
    let resolved = |slug: &str, effort: &str| {
        let asked = selection(json!({ "model": slug, "options": [{ "id": "effort", "value": effort }] }));
        resolve_effort_level(Some(&asked), Some(&model(slug)))
    };
    assert_eq!(resolved("haiku", "max"), None);
    assert_eq!(resolved("sonnet", "max"), Some(EffortLevel::Max));
    assert_eq!(resolved("sonnet", "ultra"), None);
}

/// a launch naming no effort gets the catalogue default, high
#[test]
fn a_launch_naming_no_effort_gets_the_catalogue_default_high() {
    let built = build(RuntimeMode::ApprovalRequired, Some(json!({ "model": "sonnet" })));
    assert_eq!(built.options.effort, Some(EffortLevel::High));
    assert_eq!(built.effort, Some(EffortLevel::High));
    // The picker marks the same choice it applies.
    let descriptor = descriptor(&model("sonnet"), "effort").unwrap();
    assert_eq!(descriptor["type"], "select");
    let marked = descriptor["options"].as_array().unwrap().iter().find(|option| option["isDefault"] == true).unwrap();
    assert_eq!(marked["id"], "high");
}

/// applies no default effort without a live catalogue entry to validate it
#[test]
fn applies_no_default_effort_without_a_live_catalogue_entry_to_validate_it() {
    // Fallback alias: capabilities unknown, the CLI keeps its own default.
    assert_eq!(resolve_effort_level(Some(&selection(json!({ "model": "opus" }))), Some(fallback_model("opus"))), None);
    // Haiku advertises no effort support at all.
    assert_eq!(resolve_effort_level(Some(&selection(json!({ "model": "haiku" }))), Some(&model("haiku"))), None);
    // No model selection at all: nothing to validate the default against.
    assert_eq!(build(RuntimeMode::ApprovalRequired, None).options.effort, None);
}

/// keeps the CLI's resolved id beside the launch alias
#[test]
fn keeps_the_clis_resolved_id_beside_the_launch_alias() {
    let model = model("default");
    assert_eq!(model.sub_provider.as_deref(), Some("claude-opus-4-8[1m]"));
    assert_eq!(model.is_default, Some(true));
}

// ---------------------------------------------------------------------------
// Agent Profiles (spec 2026-10-18 §6.0, §6.1)
// ---------------------------------------------------------------------------

/// The `{} as never` instance: nothing here connects to it.
struct NoInstance;
impl SdkMcpInstance for NoInstance {
    fn connect(self: Rc<Self>, _: Rc<dyn mcp_sdk::shared::transport::Transport>) -> rt::LocalBoxFuture<'static, rt::Result<()>> {
        unreachable!("no launch here starts a query")
    }
}
fn session_tools(names: &[&str]) -> ClaudeSessionToolsLaunch {
    let names = Rc::new(names.iter().map(|name| name.to_string()).collect());
    ClaudeSessionToolsLaunch {
        server: McpSdkServerConfigWithInstance::new("orquester", Rc::new(NoInstance)),
        instructions: "ORQUESTER BLOCK".into(),
        allowed_tools: vec!["mcp__orquester__send_message".into()],
        deny: vec!["orquester-daemon".into()],
        names: Rc::new(move || Rc::clone(&names)),
        release: Rc::new(|| {}),
    }
}

fn profile_launch() -> ClaudeProfileLaunch {
    ClaudeProfileLaunch {
        plugins: json::from_value(json!([
            { "type": "local", "path": "/prepared/v-1/plugin" },
            { "type": "local", "path": "/prepared/v-1/plugins/pl1", "skipMcpDiscovery": true },
        ]))
        .unwrap(),
        skills: Some(["dev:review", "toolbox:fmt", "workflow-authoring", "proj-skill"].map(String::from).to_vec()),
        instructions: "Be brief.".into(),
        hooks: json::from_value(json!({ "Stop": [{ "hooks": [{ "type": "command", "command": "echo stop" }] }] })).unwrap(),
        disable_workflows: false,
        disable_builtin_tools: None,
        carried_settings: doc(json!({
            "model": "opus",
            "permissions": { "allow": ["Bash(ls:*)"] },
            "env": { "TOKEN": "carried-secret" },
            "alwaysThinkingEnabled": false,
            "autoMemoryEnabled": true,
            "deniedMcpServers": [{ "serverCommand": ["evil"] }],
        })),
        disabled_plugin_ids: vec!["gplug@mkt".into(), "projplug@mkt".into()],
        mcp_servers: json::from_value(json!({ "search": { "type": "stdio", "command": "s", "env": { "API_KEY": "mcp-secret" } } })).unwrap(),
    }
}

fn files() -> ClaudeProfileLaunchFiles {
    claude_profile_launch_files("/appdir/tmp", "t1")
}
fn query_profile(launch: Option<ClaudeProfileLaunch>) -> Option<ClaudeQueryProfile> {
    launch.map(|launch| ClaudeQueryProfile { launch, files: files() })
}

fn build_with(profile: Option<ClaudeProfileLaunch>, model_selection: Option<Value>) -> BuiltClaudeQueryOptions {
    let mut input = input(RuntimeMode::ApprovalRequired, &ACCOUNT_ENV);
    input.model_selection = model_selection.map(selection);
    input.session_tools = Some(session_tools(&["send_message"]));
    input.profile = query_profile(profile);
    build_claude_query_options(input)
}
/// `built.profileFiles?.settings`.
fn file_settings(built: &BuiltClaudeQueryOptions) -> Value {
    Value::Object(built.profile_files.as_ref().unwrap().settings.clone())
}
fn appended(options: &Value) -> &str {
    options["systemPrompt"]["append"].as_str().unwrap()
}

// --- claude launch — NODE_OPTIONS (the plugins' tsc preload) ---

const PRELOAD: &str = "--require \"/appdir/daemon/plugins/ts-rust/preload.cjs\"";
fn with_node_options(profile: Option<ClaudeProfileLaunch>, settings_node_options: Option<&str>) -> BuiltClaudeQueryOptions {
    let mut input = input(RuntimeMode::ApprovalRequired, &[("PATH", "/usr/bin"), ("HOME", "/home/orq"), ("NODE_OPTIONS", PRELOAD)]);
    input.settings_node_options = settings_node_options.map(Into::into);
    input.profile = query_profile(profile);
    build_claude_query_options(input)
}

/// rides the flag-tier env, which the SDK passes on (it deletes NODE_OPTIONS from options.env)
#[test]
fn rides_the_flag_tier_env_which_the_sdk_passes_on() {
    assert_eq!(shown(&with_node_options(None, None).options)["settings"]["env"], json!({ "NODE_OPTIONS": PRELOAD }));
}

/// keeps the settings files' value in front, since the flag tier replaces it
#[test]
fn keeps_the_settings_files_value_in_front_since_the_flag_tier_replaces_it() {
    let options = shown(&with_node_options(None, Some("--max-old-space-size=4096")).options);
    assert_eq!(options["settings"]["env"], json!({ "NODE_OPTIONS": format!("--max-old-space-size=4096 {PRELOAD}") }));
}

/// is absent without a NODE_OPTIONS in the env
#[test]
fn is_absent_without_a_node_options_in_the_env() {
    let options = shown(&build(RuntimeMode::ApprovalRequired, Some(json!({ "model": "haiku" }))).options);
    assert_eq!(options.get("settings").and_then(|settings| settings.get("env")), None);
}

/// a profile chat merges it into the carried env instead of replacing that
#[test]
fn a_profile_chat_merges_it_into_the_carried_env_instead_of_replacing_that() {
    let built = with_node_options(Some(profile_launch()), Some("--from-user"));
    let expected = json!({ "TOKEN": "carried-secret", "NODE_OPTIONS": format!("--from-user {PRELOAD}") });
    assert_eq!(file_settings(&built)["env"], expected);
}

// --- claude launch — autocompact limits ---

fn settings_with(carried_settings: Option<Value>) -> Value {
    let mut input = input(RuntimeMode::ApprovalRequired, &[("PATH", "/usr/bin"), ("HOME", "/home/orq")]);
    input.auto_compact_limits = Some([("claude-opus-4-8".to_owned(), 800_000)].into_iter().collect());
    let launch = carried_settings.map(|carried| ClaudeProfileLaunch { carried_settings: doc(carried), ..profile_launch() });
    input.profile = query_profile(launch);
    let built = build_claude_query_options(input);
    match &built.profile_files {
        Some(_) => file_settings(&built),
        None => shown(&built.options)["settings"].clone(),
    }
}

/// is a window per model in the flag settings, under the id the catalogue names
#[test]
fn is_a_window_per_model_in_the_flag_settings_under_the_id_the_catalogue_names() {
    assert_eq!(settings_with(None)["modelSettings"], json!({ "claude-opus-4-8": { "autoCompactWindow": 800_000 } }));
    assert_eq!(model("default").auto_compact.unwrap().key, "claude-opus-4-8", "without the [1m] mark");
}

/// a profile chat keeps what the carried settings say about models
#[test]
fn a_profile_chat_keeps_what_the_carried_settings_say_about_models() {
    let carried = json!({
        "modelSettings": { "claude-opus-4-8": { "autoCompactWindow": 300_000, "other": 1 }, "claude-sonnet-5": { "other": 2 } },
    });
    let expected = json!({ "claude-opus-4-8": { "autoCompactWindow": 800_000, "other": 1 }, "claude-sonnet-5": { "other": 2 } });
    assert_eq!(settings_with(Some(carried))["modelSettings"], expected);
}

// --- claude launch — ENABLE_TOOL_SEARCH auto modes ---

fn with_tool_search(setting: Option<&str>, profile: Option<ClaudeProfileLaunch>, node_options: Option<&str>) -> BuiltClaudeQueryOptions {
    let mut env = vec![("PATH", "/usr/bin"), ("HOME", "/home/orq")];
    env.extend(node_options.map(|value| ("NODE_OPTIONS", value)));
    let mut input = input(RuntimeMode::ApprovalRequired, &env);
    input.tool_search_setting = setting.map(Into::into);
    input.profile = query_profile(profile);
    build_claude_query_options(input)
}

/// auto tool-search modes reach the flag tier alongside NODE_OPTIONS; explicit choices stay untouched
#[test]
fn auto_tool_search_modes_reach_the_flag_tier_alongside_node_options() {
    // Independent CLI configuration values, observed at the SDK launch boundary. Include the thresholds that already mean always-on/off,
    // numeric spellings accepted by Claude Code, and an invalid suffix's documented auto fallback.
    let rows = [
        (None, false),
        (Some("true"), false),
        (Some("false"), false),
        (Some("auto"), true),
        (Some("auto:25"), true),
        (Some("auto:0"), false),
        (Some("auto:100"), false),
        (Some("auto:-5"), false),
        (Some("auto:150"), false),
        (Some("auto:abc"), true),
        (Some("auto:1e1"), true),
        (Some("auto:1e2"), false),
        (Some("auto:1_000"), false),
    ];
    for (value, switched) in rows {
        let options = shown(&with_tool_search(value, None, Some("--preload")).options);
        let mut expected = json!({ "NODE_OPTIONS": "--preload" });
        if switched {
            expected["ENABLE_TOOL_SEARCH"] = "true".into();
        }
        assert_eq!(options["settings"]["env"], expected, "ENABLE_TOOL_SEARCH={value:?}");
    }
}

/// a profile chat overrides the carried user value in its settings file
#[test]
fn a_profile_chat_overrides_the_carried_user_value_in_its_settings_file() {
    let carrying = |env: Value| Some(ClaudeProfileLaunch { carried_settings: doc(json!({ "env": env })), ..profile_launch() });
    let built = with_tool_search(Some("auto"), carrying(json!({ "TOKEN": "carried-secret", "ENABLE_TOOL_SEARCH": "auto" })), None);
    assert_eq!(file_settings(&built)["env"], json!({ "TOKEN": "carried-secret", "ENABLE_TOOL_SEARCH": "true" }));
    let kept = with_tool_search(Some("false"), carrying(json!({ "ENABLE_TOOL_SEARCH": "false" })), None);
    assert_eq!(file_settings(&kept)["env"], json!({ "ENABLE_TOOL_SEARCH": "false" }));
}

// --- claude launch — Agent Profile chats (spec 2026-10-18 §6.1) ---

fn thinking_on_default() -> Option<Value> {
    Some(json!({ "model": "default", "options": [{ "id": "thinking", "value": true }] }))
}

/// a Global chat is untouched: user source, no strict MCP, no plugins, no skills, no launch files
#[test]
fn a_global_chat_is_untouched() {
    let built = build_with(None, thinking_on_default());
    let options = shown(&built.options);
    assert_eq!(options["settingSources"], json!(["user", "project", "local"]));
    assert_eq!(built.options.strict_mcp_config, None);
    assert_eq!(built.options.plugins, None);
    assert_eq!(built.options.skills, None);
    assert!(built.profile_files.is_none());
    assert_eq!(
        options["settings"],
        json!({
            "alwaysThinkingEnabled": true,
            "showThinkingSummaries": true,
            "deniedMcpServers": [{ "serverName": "orquester" }, { "serverName": "orquester-daemon" }],
        })
    );
    assert_eq!(options["env"].get("ENABLE_CLAUDEAI_MCP_SERVERS"), None);
    assert_eq!(options["env"].get("CLAUDE_CODE_DISABLE_AUTO_MEMORY"), None);
    assert_eq!(options["extraArgs"], json!({ "thinking-display": "summarized" }));
    assert!(appended(&options).ends_with("ORQUESTER BLOCK"));
}

/// a profile chat gets the §6.1 recipe
#[test]
fn a_profile_chat_gets_the_6_1_recipe() {
    let options = shown(&build_with(Some(profile_launch()), None).options);
    assert_eq!(options["settingSources"], json!(["project", "local"]));
    assert_eq!(options["strictMcpConfig"], true);
    // Only Orquester's in-process server rides `mcpServers` (argv); the profile's are in the file.
    assert_eq!(options["mcpServers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["orquester"]);
    assert_eq!(options["allowedTools"], json!(["mcp__orquester__send_message"]));
    assert_eq!(options["disallowedTools"], json!(["mcp__orquester-daemon"]));
    assert_eq!(
        options["plugins"],
        json!([
            { "type": "local", "path": "/prepared/v-1/plugin" },
            { "type": "local", "path": "/prepared/v-1/plugins/pl1", "skipMcpDiscovery": true },
        ])
    );
    assert_eq!(options["skills"], json!(["dev:review", "toolbox:fmt", "workflow-authoring", "proj-skill"]));
    assert!(
        appended(&options).ends_with("ORQUESTER BLOCK\n\nBe brief."),
        "the profile's instructions follow the runtime and Orquester blocks"
    );
    assert_eq!(options["settings"], files().settings, "settings ride a 0600 file, never argv");
    assert_eq!(options["extraArgs"]["mcp-config"], files().mcp_config);
    assert_eq!(options["env"]["CLAUDE_CONFIG_DIR"], "/homes/acc/home", "the account's config dir stays");
    assert_eq!(options["env"]["ENABLE_CLAUDEAI_MCP_SERVERS"], "false");
    assert_eq!(options["env"]["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
}

/// no secret reaches the options themselves (argv)
#[test]
fn no_secret_reaches_the_options_themselves() {
    let serialized = json::stringify(&build_with(Some(profile_launch()), None).options);
    assert!(!serialized.contains("mcp-secret"));
    assert!(!serialized.contains("carried-secret"));
}

/// merges the settings: carried < chat keys < recipe; denials concatenated; plugins switched off
#[test]
fn merges_the_settings_carried_chat_keys_recipe() {
    let built = build_with(Some(profile_launch()), thinking_on_default());
    assert_eq!(
        file_settings(&built),
        json!({
            "model": "opus",
            "permissions": { "allow": ["Bash(ls:*)"] },
            "env": { "TOKEN": "carried-secret" },
            // The chat's chip beats the carried user setting.
            "alwaysThinkingEnabled": true,
            "showThinkingSummaries": true,
            "deniedMcpServers": [{ "serverCommand": ["evil"] }, { "serverName": "orquester" }, { "serverName": "orquester-daemon" }],
            "enabledPlugins": { "gplug@mkt": false, "projplug@mkt": false },
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "echo stop" }] }] },
            // The recipe beats the carried `autoMemoryEnabled: true`.
            "autoMemoryEnabled": false,
            "syncClaudeAiSkills": false,
            "syncClaudeAiPlugins": false,
            "disableClaudeAiConnectors": true,
        })
    );
    assert_eq!(
        built.profile_files.unwrap().mcp_config,
        Some(doc(json!({ "mcpServers": { "search": { "type": "stdio", "command": "s", "env": { "API_KEY": "mcp-secret" } } } })))
    );
}

/// a profile without built-in tools passes tools: [] and loads MCP tools up front
#[test]
fn a_profile_without_built_in_tools_passes_no_tools_and_loads_mcp_tools_up_front() {
    let off = build_with(
        Some(ClaudeProfileLaunch {
            disable_builtin_tools: Some(true),
            carried_settings: doc(json!({ "env": { "TOKEN": "carried-secret", "ENABLE_TOOL_SEARCH": "true" } })),
            ..profile_launch()
        }),
        None,
    );
    let options = shown(&off.options);
    assert_eq!(options["tools"], json!([]));
    assert_eq!(file_settings(&off)["env"], json!({ "TOKEN": "carried-secret", "ENABLE_TOOL_SEARCH": "false" }));
    assert_eq!(options["env"]["ENABLE_TOOL_SEARCH"], "false");
    assert_eq!(options["env"]["MAX_MCP_OUTPUT_TOKENS"], "60000", "its tool results are its work");
    assert_eq!(options["allowedTools"], json!(["mcp__orquester__send_message"]), "the session tools stay pre-approved");
    let on = shown(&build_with(Some(profile_launch()), None).options);
    assert_eq!(on.get("tools"), None);
    assert_eq!(on["env"].get("ENABLE_TOOL_SEARCH"), None);
}

/// a profile without built-in tools loads no filesystem settings (no CLAUDE.md walked up from its cwd)
#[test]
fn a_profile_without_built_in_tools_loads_no_filesystem_settings() {
    let without = ClaudeProfileLaunch { disable_builtin_tools: Some(true), ..profile_launch() };
    assert_eq!(shown(&build_with(Some(without), None).options)["settingSources"], json!([]));
    assert_eq!(shown(&build_with(Some(profile_launch()), None).options)["settingSources"], json!(["project", "local"]));
}

/// the Workflow tool off adds disableWorkflows; no MCP server means no --mcp-config
#[test]
fn the_workflow_tool_off_adds_disable_workflows_and_no_mcp_server_means_no_mcp_config() {
    let launch =
        ClaudeProfileLaunch { disable_workflows: true, mcp_servers: Default::default(), disabled_plugin_ids: vec![], ..profile_launch() };
    let built = build_with(Some(launch), None);
    let settings = file_settings(&built);
    assert_eq!(settings["disableWorkflows"], true);
    assert_eq!(settings.get("enabledPlugins"), None);
    assert!(built.profile_files.as_ref().unwrap().mcp_config.is_none());
    assert_eq!(shown(&built.options)["extraArgs"].get("mcp-config"), None);
}

/// built-in skills shown: no `skills` option; no instructions: the append is unchanged
#[test]
fn built_in_skills_shown_no_skills_option_and_no_instructions_leaves_the_append_unchanged() {
    let launch = ClaudeProfileLaunch { skills: None, instructions: String::new(), ..profile_launch() };
    let options = shown(&build_with(Some(launch), None).options);
    assert_eq!(options.get("skills"), None);
    assert!(appended(&options).ends_with("ORQUESTER BLOCK"));
}

// --- claude launch — a turn that refers to another chat ---

async fn context_for(names: &[&str], prompt: &str) -> Option<String> {
    let mut input = input(RuntimeMode::ApprovalRequired, &[("PATH", "/usr/bin")]);
    input.session_tools = Some(session_tools(names));
    let hooks = build_claude_query_options(input).options.hooks.expect("a chat with session tools gets the hook");
    let hook = hooks[&HookEvent::UserPromptSubmit][0].hooks[0].clone();
    let event = json!({
        "hook_event_name": "UserPromptSubmit", "prompt": prompt, "session_id": "s", "transcript_path": "/t", "cwd": "/work/project",
    });
    let output = hook(event, None, HookCallbackOptions { signal: AbortController::new().signal() }).await.unwrap();
    output["hookSpecificOutput"]["additionalContext"].as_str().map(Into::into)
}

/// gets Orquester's hint as context, not text, while search_sessions is advertised
#[rt::test]
async fn gets_orquesters_hint_as_context_while_search_sessions_is_advertised() {
    let mention = "In another session I'm porting the game; that session said X.";
    assert_eq!(context_for(&["search_sessions", "read_transcript"], mention).await.as_deref(), Some(SESSION_MENTION_HINT));
    assert_eq!(context_for(&["search_sessions"], "Fix the login session timeout").await, None);
    assert_eq!(context_for(&["send_message"], "In another session I'm porting the game.").await, None);
}
