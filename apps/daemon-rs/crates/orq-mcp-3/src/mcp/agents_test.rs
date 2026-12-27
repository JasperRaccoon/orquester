//! Port of apps/daemon/src/mcp/agents.test.ts
use super::{
    AgentModelOptionView, AgentModelView, AgentView, LoadAgentsOptions, ModelSelectionInput, ResolvedSelection, find_agent, load_agents,
    resolve_model_selection, validate_account_id,
};
use crate::mcp::fixtures::stamp;
use crate::mcp::testing::FakeDaemonApi;
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, ProviderOptionChoice, ProviderOptionSelectionValue, ProviderOptionType};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonResponse};
use orq_mcp_1::mcp::errors::ToolError;
use serde_json::{Value, json};
use std::rc::Rc;

fn registry() -> Value {
    json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [
        { "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "version": "2.1.280", "chat": { "adapter": "claude" } },
        { "id": "codex", "kind": "agent", "name": "Codex", "bin": ["codex"], "enabled": true, "installState": "idle", "chat": { "adapter": "codex" } },
        { "id": "grok", "kind": "agent", "name": "Grok Build", "bin": ["grok"], "enabled": false, "installState": "idle", "chat": { "adapter": "grok" } },
        { "id": "deepseek", "kind": "agent", "name": "DeepSeek", "bin": ["deepseek"], "enabled": false, "installState": "idle" }
    ] })
}
fn claude_row(models: Value) -> Value {
    json!({
        "id": "claude", "refIds": ["claude"], "installed": true, "version": "2.1.280", "status": "ready", "auth": { "status": "authenticated", "label": "system" },
        "checkedAt": stamp(0), "slashCommands": [], "skills": [],
        "capabilities": {
            "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
            "compaction": { "type": "slash-command", "command": "/compact" }, "supportsBackgroundTasks": true, "supportsTaskStop": true
        },
        "models": models
    })
}
fn provider_list() -> Vec<Value> {
    let claude = claude_row(json!([
        { "slug": "default", "name": "Default · Opus", "isDefault": true, "capabilities": { "optionDescriptors": [
            { "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] },
            { "id": "thinking", "label": "Thinking", "type": "boolean" }
        ] } },
        { "slug": "haiku", "name": "Haiku", "capabilities": { "optionDescriptors": [] } },
        { "slug": "old", "name": "Old", "isLegacy": true, "capabilities": null }
    ]));
    let grok = json!({
        "id": "grok", "refIds": ["grok"], "installed": false, "version": null, "status": "unknown", "auth": { "status": "unknown" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [],
        "capabilities": { "sessionModelSwitch": "in-session", "showPlanModeToggle": false, "reportsContextWindow": true, "compaction": { "type": "slash-command", "command": "/compact" } },
        "models": [{ "slug": "grok-4.6", "name": "Grok 4.6", "isDefault": true, "capabilities": { "optionDescriptors": [
            { "id": "reasoningEffort", "label": "Reasoning", "type": "select", "options": [{ "id": "high", "label": "High", "isDefault": true }, { "id": "low", "label": "Low" }] }
        ] } }]
    });
    vec![claude, grok]
}
fn accounts() -> Value {
    json!({ "accounts": [
        { "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": null, "plan": "max", "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) },
        { "id": "acc-2", "agent": "codex", "label": "eduard@x.io", "email": "eduard@x.io", "plan": null, "needsReauth": true, "createdAt": stamp(0), "importedAt": stamp(0) },
        { "id": "acc-3", "agent": "codex", "label": "other@x.io", "email": "other@x.io", "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) }
    ], "defaults": { "claude": "acc-1", "codex": "acc-2", "grok": null } })
}

fn ok(body: Value) -> DaemonResponse {
    DaemonResponse { status: 200, body }
}
/// A daemon whose providers read answers `body`.
fn serving(body: Value) -> Rc<FakeDaemonApi> {
    FakeDaemonApi::new()
        .on(DaemonMethod::Get, "/api/registry", ok(registry()))
        .on(DaemonMethod::Get, "/api/agent/providers", ok(body))
        .on(DaemonMethod::Get, "/api/agent-accounts", ok(accounts()))
}
fn hosting(host: &str, providers: Vec<Value>) -> Rc<FakeDaemonApi> {
    serving(json!({ "hostInstanceId": host, "providers": providers }))
}
fn api() -> Rc<FakeDaemonApi> {
    hosting("h1", provider_list())
}
async fn load(api: &FakeDaemonApi) -> Vec<AgentView> {
    load_agents(api, LoadAgentsOptions::default()).await.unwrap()
}
async fn load_with_legacy(api: &FakeDaemonApi) -> Vec<AgentView> {
    load_agents(api, LoadAgentsOptions { include_legacy_models: true }).await.unwrap()
}
async fn claude() -> AgentView {
    load(&api()).await.swap_remove(0)
}
fn slugs(agent: &AgentView) -> Vec<&str> {
    agent.models.iter().map(|m| m.slug.as_str()).collect()
}
fn as_json<T: serde::Serialize>(value: &T) -> Value {
    rt::json::to_value(value)
}

/// `resolveModelSelection(agent, input)`, its input read from JSON.
fn resolve(agent: &AgentView, input: Value) -> rt::Result<ResolvedSelection> {
    let options: Option<IndexMap<String, ProviderOptionSelectionValue>> = input.get("options").map(|o| serde_json::from_value(o.clone()).unwrap());
    let current: Option<ModelSelection> = input.get("current").map(|c| serde_json::from_value(c.clone()).unwrap());
    let model = input.get("model").and_then(Value::as_str);
    resolve_model_selection(agent, ModelSelectionInput { model, options: options.as_ref(), current: current.as_ref() })
}
#[track_caller]
fn assert_resolves(agent: &AgentView, input: Value, model: &str, options: Value) {
    let resolved = resolve(agent, input).unwrap();
    assert_eq!((resolved.model.as_str(), as_json(&resolved.options)), (model, options));
}
#[track_caller]
fn refusal<T: std::fmt::Debug>(result: rt::Result<T>) -> ToolError {
    let error = result.expect_err("a refusal");
    error.downcast_ref::<ToolError>().unwrap_or_else(|| panic!("{error:?}")).clone()
}
/// The message refusing `input`, always an INVALID_ARGUMENT.
#[track_caller]
fn refused(agent: &AgentView, input: Value) -> String {
    let error = refusal(resolve(agent, input));
    assert_eq!(error.code, "INVALID_ARGUMENT");
    error.message
}

/// "loadAgents lists only chat-capable entries with models, options, accounts and defaults"
#[rt::test]
async fn load_agents_lists_only_chat_capable_entries() {
    let agents = load(&api()).await;
    assert_eq!(agents.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["claude", "codex", "grok"]);
    let claude = &agents[0];
    assert_eq!((claude.adapter.as_str(), claude.enabled, claude.version.as_deref(), claude.auth.status.as_str()), ("claude", true, Some("2.1.280"), "authenticated"));
    assert_eq!(slugs(claude), ["default", "haiku"]);
    assert!(claude.models[0].is_default);
    // The picker's view: each option names the value a launch naming none gets.
    assert_eq!(
        as_json(&claude.models[0].options[0]),
        json!({ "id": "effort", "label": "Effort", "type": "select", "values": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }], "default": "medium" })
    );
    assert_eq!(as_json(&claude.models[0].options[1]), json!({ "id": "thinking", "label": "Thinking", "type": "boolean" }));
    assert_eq!(claude.effort_option_id, "effort");
    assert_eq!(
        as_json(&claude.supports),
        json!({ "planMode": true, "rollback": true, "compaction": true, "backgroundTasks": true, "taskStop": true, "goals": null, "contextWindow": true })
    );
    assert_eq!(
        as_json(&claude.accounts),
        json!([
            { "id": "system", "label": "System", "email": null, "plan": null, "needsReauth": false, "isDefault": false },
            { "id": "acc-1", "label": "jasperclaude", "email": null, "plan": "max", "needsReauth": false, "isDefault": true }
        ])
    );
    assert_eq!(claude.default_account_id, "acc-1");
    let grok = &agents[2];
    assert!(!grok.enabled && !grok.installed);
    assert_eq!((grok.effort_option_id.as_str(), grok.default_account_id.as_str()), ("reasoningEffort", "system"));
    assert_eq!(as_json(&grok.accounts), json!([{ "id": "system", "label": "System", "email": null, "plan": null, "needsReauth": false, "isDefault": true }]));
    assert_eq!(load_with_legacy(&api()).await[0].models.len(), 3);
}

/// "resolveModelSelection: defaults, validation, effort alias, merge with current, drop foreign options"
#[rt::test]
async fn resolve_model_selection_validates_and_merges() {
    let agents = load(&api()).await;
    let claude = &agents[0];
    assert_resolves(claude, json!({}), "default", json!([]));
    assert_resolves(
        claude,
        json!({ "model": "default", "options": { "effort": "high", "thinking": true } }),
        "default",
        json!([{ "id": "effort", "value": "high" }, { "id": "thinking", "value": true }]),
    );
    assert_resolves(claude, json!({ "model": "default", "options": { "effort": "High" } }), "default", json!([{ "id": "effort", "value": "high" }]));
    for (input, names) in [
        (json!({ "model": "sonnet-9" }), "default, haiku"),
        (json!({ "model": "default", "options": { "effort": "ultra" } }), "medium, high"),
        (json!({ "model": "default", "options": { "thinking": "yes" } }), "boolean"),
        (json!({ "model": "default", "options": { "turbo": true } }), "effort, thinking"),
    ] {
        let message = refused(claude, input);
        assert!(message.contains(names), "{message}");
    }
    assert_resolves(
        claude,
        json!({ "options": { "effort": "high" }, "current": { "model": "default", "options": [{ "id": "thinking", "value": true }] } }),
        "default",
        json!([{ "id": "thinking", "value": true }, { "id": "effort", "value": "high" }]),
    );
    assert_resolves(claude, json!({ "model": "haiku", "current": { "model": "default", "options": [{ "id": "effort", "value": "high" }] } }), "haiku", json!([]));
    assert_resolves(&agents[2], json!({ "options": { "effort": "low" } }), "grok-4.6", json!([{ "id": "reasoningEffort", "value": "low" }]));
}

/// "a model without option descriptors takes no options, as the GUI shows it no chips: any is refused; an empty catalogue refuses"
#[rt::test]
async fn a_model_without_descriptors_takes_no_options() {
    let claude = claude().await;
    for input in [
        json!({ "model": "haiku", "options": { "effort": "max" } }),
        // Not even an option the agent's other models take.
        json!({ "model": "haiku", "options": { "thinking": true } }),
        // update_session's options-only change on such a model: the head's model, and still nothing to set.
        json!({ "options": { "effort": "high" }, "current": { "model": "haiku", "options": [] } }),
    ] {
        assert_eq!(refused(&claude, input), "haiku takes no options.");
    }
    // No options at all is fine, and an empty object is none.
    assert_resolves(&claude, json!({ "model": "haiku" }), "haiku", json!([]));
    assert_resolves(&claude, json!({ "model": "haiku", "options": {} }), "haiku", json!([]));
    let message = refused(&AgentView { models: vec![], ..claude }, json!({}));
    assert!(message.contains("Still loading"), "{message}");
}

/// "validateAccountId accepts system and family accounts, refuses the rest with the valid list"
#[rt::test]
async fn validate_account_id_accepts_system_and_family_accounts() {
    let agents = load(&api()).await;
    let valid = |agent: usize, id: Option<&str>| validate_account_id(&agents[agent], id).unwrap();
    assert_eq!(valid(0, None), None);
    assert_eq!(valid(0, Some("system")).as_deref(), Some("system"));
    assert_eq!(valid(0, Some("acc-1")).as_deref(), Some("acc-1"));
    let foreign = refusal(validate_account_id(&agents[0], Some("acc-2")));
    assert_eq!(foreign.code, "INVALID_ARGUMENT");
    assert!(foreign.message.contains("acc-1"), "{}", foreign.message);
    assert_eq!(valid(1, Some("acc-3")).as_deref(), Some("acc-3"), "every account of the family, none held back");
    assert_eq!(refusal(validate_account_id(&agents[1], Some("acc-1"))).code, "INVALID_ARGUMENT");
}

/// "supports.goals projects the provider's goal capability into the MCP catalogue"
#[rt::test]
async fn supports_goals_projects_the_goal_capability() {
    let goals = json!({ "command": "host", "actions": ["pause", "resume", "clear"], "continuesAcrossTurns": true });
    let codex = json!({
        "id": "codex", "refIds": ["codex"], "installed": true, "version": "0.130.0", "status": "ready", "auth": { "status": "authenticated" },
        "checkedAt": stamp(0), "slashCommands": [], "skills": [], "models": [],
        "capabilities": {
            "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
            "compaction": { "type": "native" }, "promptlessTurnContinuation": true, "goals": goals
        }
    });
    let mut providers = provider_list();
    providers.push(codex);
    let agents = load(&hosting("h1", providers)).await;
    assert_eq!(
        as_json(&find_agent(&agents, "codex").unwrap().supports),
        json!({ "planMode": true, "rollback": true, "compaction": true, "backgroundTasks": false, "taskStop": false, "goals": goals, "contextWindow": true })
    );
}

/// "an empty model never wins: an empty current or input model resolves like an omitted one, and its options are validated"
#[rt::test]
async fn an_empty_model_never_wins() {
    let claude = claude().await;
    let current = json!({ "model": "", "options": [] });
    assert_resolves(&claude, json!({ "options": { "effort": "high" }, "current": current }), "default", json!([{ "id": "effort", "value": "high" }]));
    let message = refused(&claude, json!({ "options": { "effort": "ultra" }, "current": current }));
    assert!(message.contains("medium, high"), "{message}");
    assert_resolves(&claude, json!({ "model": "" }), "default", json!([]));
    assert_resolves(&claude, json!({ "model": "", "current": { "model": "haiku" } }), "haiku", json!([]));
}

/// "a model switch carries an option only when the new model advertises it and accepts the carried value"
#[rt::test]
async fn a_model_switch_carries_only_accepted_options() {
    let effort = |ids: &[&str]| AgentModelOptionView {
        id: "effort".into(),
        label: "Effort".into(),
        r#type: ProviderOptionType::Select,
        description: None,
        values: Some(ids.iter().map(|&id| ProviderOptionChoice { id: id.into(), label: id.into(), ..Default::default() }).collect()),
        default: None,
    };
    let thinking = AgentModelOptionView {
        id: "thinking".into(),
        label: "Thinking".into(),
        r#type: ProviderOptionType::Boolean,
        description: None,
        values: None,
        default: None,
    };
    let model = |slug: &str, name: &str, is_default: bool, options: Vec<AgentModelOptionView>| AgentModelView {
        slug: slug.into(),
        name: name.into(),
        sub_provider: None,
        hint: None,
        is_default,
        is_legacy: None,
        context_window: None,
        options,
        short_name: None,
    };
    let models = vec![
        model("opus", "Opus", true, vec![effort(&["low", "medium", "high", "max"])]),
        model("sonnet", "Sonnet", false, vec![effort(&["low", "medium", "high"]), thinking]),
    ];
    let agent = AgentView { models, ..claude().await };
    let switch = |effort: &str, thinking: Value| {
        json!({ "model": "sonnet", "current": { "model": "opus", "options": [{ "id": "effort", "value": effort }, { "id": "thinking", "value": thinking }] } })
    };
    assert_resolves(&agent, switch("max", true.into()), "sonnet", json!([{ "id": "thinking", "value": true }]));
    assert_resolves(&agent, switch("high", "on".into()), "sonnet", json!([{ "id": "effort", "value": "high" }]));
}

/// "a degraded provider row (an older host's) is normalised field by field, never thrown on"
#[rt::test]
async fn a_degraded_provider_row_is_normalised() {
    let degraded = hosting("h0", vec![
        Value::Null,
        "junk".into(),
        // No models, no auth, no capabilities at all.
        json!({ "id": "claude", "refIds": ["claude"], "installed": true, "version": "2.0.0", "status": "ready" }),
        json!({
            "id": "grok", "refIds": ["grok"], "installed": "yes", "version": 7, "status": 3, "auth": { "status": 42, "label": 9 }, "message": { "x": 1 },
            "capabilities": { "showPlanModeToggle": "yes", "supportsConversationRollback": 1, "compaction": null, "reportsContextWindow": "true", "supportsBackgroundTasks": {} },
            "models": [
                null,
                { "name": "no slug" },
                { "slug": "grok-4.6", "name": "Grok 4.6", "isDefault": true, "capabilities": { "optionDescriptors": [
                    { "id": "reasoningEffort", "label": "Reasoning", "type": "select" }, // a select with no choices: nothing to pick, left out
                    { "id": "fast", "label": "Fast", "type": "boolean" },
                    { "id": "tier", "label": "Tier", "type": "select", "options": [{ "id": "flex", "label": "Flex" }, null, { "label": "no id" }] },
                    "junk"
                ] } },
                { "slug": "grok-mini", "name": "Grok mini", "capabilities": { "optionDescriptors": "not a list" } }
            ]
        }),
    ]);
    let nothing = json!({ "planMode": false, "rollback": false, "compaction": false, "backgroundTasks": false, "taskStop": false, "goals": null, "contextWindow": false });
    let agents = load(&degraded).await;
    let claude = find_agent(&agents, "claude").unwrap();
    assert_eq!(claude.models, []);
    assert_eq!((as_json(&claude.auth), claude.installed, claude.status.as_str()), (json!({ "status": "unknown" }), true, "ready"));
    assert_eq!(as_json(&claude.supports), nothing);
    let grok = find_agent(&agents, "grok").unwrap();
    assert_eq!(as_json(&grok.auth), json!({ "status": "unknown" }));
    assert_eq!((grok.installed, grok.status.as_str(), &grok.message, &grok.version), (false, "unknown", &None, &None));
    assert_eq!(as_json(&grok.supports), nothing, "a flag counts only when it is really true");
    let models: Vec<Value> = grok.models.iter().map(|m| json!([m.slug, m.options])).collect();
    assert_eq!(
        Value::from(models),
        json!([
            ["grok-4.6", [{ "id": "fast", "label": "Fast", "type": "boolean" }, { "id": "tier", "label": "Tier", "type": "select", "values": [{ "id": "flex", "label": "Flex" }] }]],
            ["grok-mini", []]
        ])
    );
    // A providers body that is no list at all reads like a failed read: no snapshot.
    for body in [json!({ "hostInstanceId": "h0", "providers": "x" }), Value::Null, "not json".into()] {
        let agents = load(&serving(body.clone())).await;
        assert_eq!(as_json(&find_agent(&agents, "claude").unwrap().auth), json!({ "status": "unknown" }), "{body}");
    }
}

/// "a model's context window reaches the view when the catalogue states a usable one"
#[rt::test]
async fn a_usable_context_window_reaches_the_view() {
    let with_windows = hosting("h0", vec![json!({
        "id": "grok", "refIds": ["grok"], "installed": true, "version": "1", "status": "ready", "auth": { "status": "authenticated" },
        "models": [
            { "slug": "a", "name": "A", "isDefault": true, "contextWindow": 500_000, "capabilities": null },
            { "slug": "b", "name": "B", "contextWindow": "big", "capabilities": null },
            { "slug": "c", "name": "C", "contextWindow": -1, "capabilities": null }
        ]
    })]);
    let agents = load(&with_windows).await;
    let windows: Vec<_> = find_agent(&agents, "grok").unwrap().models.iter().map(|m| (m.slug.as_str(), m.context_window)).collect();
    assert_eq!(windows, [("a", Some(500_000)), ("b", None), ("c", None)]);
}

/// "the launch default is the picker's (resolveLaunchModel): a default-flagged legacy model is never chosen, and resolveModelSelection
/// agrees with defaultModel"
#[rt::test]
async fn the_launch_default_is_the_pickers() {
    let daemon = hosting("h1", vec![claude_row(json!([
        { "slug": "old", "name": "Old", "isDefault": true, "isLegacy": true, "capabilities": null },
        { "slug": "opus", "name": "Opus", "shortName": "Opus 5", "capabilities": { "optionDescriptors": [] } },
        { "slug": "haiku", "name": "Haiku", "capabilities": { "optionDescriptors": [] } }
    ]))]);
    let agents = load(&daemon).await;
    let claude = find_agent(&agents, "claude").unwrap();
    assert_eq!(claude.default_model.as_deref(), Some("opus"));
    let rows: Vec<_> = claude.models.iter().map(|m| (m.slug.as_str(), m.is_default, m.short_name.as_deref())).collect();
    assert_eq!(rows, [("opus", true, Some("Opus 5")), ("haiku", false, None)]);
    assert_eq!(resolve(claude, json!({})).unwrap().model, "opus");
    assert!(!claude.catalogue_loading);
    // Listed with legacy: still marked, still not the default.
    let agents = load_with_legacy(&daemon).await;
    let all = find_agent(&agents, "claude").unwrap();
    let rows: Vec<_> = all.models.iter().map(|m| (m.slug.as_str(), m.is_default, m.is_legacy == Some(true))).collect();
    assert_eq!(rows, [("old", false, true), ("opus", true, false), ("haiku", false, false)]);
}
