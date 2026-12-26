//! Port of apps/daemon/src/agent-host/orchestration/session-policy.test.ts
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderOptionSelection, ProviderOptionSelectionValue};
use serde_json::json;

fn session() -> ProviderSession {
    json::from_value(json!({
        "threadId": "t1",
        "status": "ready",
        "runtimeMode": "approval-required",
        "createdAt": "1970-01-01T00:00:00.000Z",
        "updatedAt": "1970-01-01T00:00:00.000Z"
    }))
    .unwrap()
}

fn capabilities() -> AdapterCapabilities {
    json::from_value(json!({
        "sessionModelSwitch": "in-session",
        "showPlanModeToggle": true,
        "reportsContextWindow": true,
        "compaction": { "type": "native" }
    }))
    .unwrap()
}

fn model(model: &str) -> ModelSelection {
    ModelSelection { model: model.to_owned(), instance_id: None, options: None, origin: rt::Origin::new() }
}

fn model_with(name: &str, id: &str, value: ProviderOptionSelectionValue) -> ModelSelection {
    ModelSelection { options: Some(vec![ProviderOptionSelection { id: id.to_owned(), value, origin: rt::Origin::new() }]), ..model(name) }
}

fn shape() -> DesiredSessionShape {
    DesiredSessionShape {
        adapter: AgentAdapterId::Codex,
        runtime_mode: RuntimeMode::ApprovalRequired,
        cwd: "/work/p".to_owned(),
        account_key: "account:acc1".to_owned(),
        model_selection: model("m1"),
        profile_key: String::new(),
        auto_compact_key: String::new(),
    }
}

fn bound(shape: DesiredSessionShape) -> BoundSessionShape {
    BoundSessionShape { shape, session: session(), prepared_dir: None }
}

/// "a profile change restarts as a PROFILE change, carrying the cursor — never an account switch"
#[test]
fn a_profile_change_restarts_as_a_profile_change() {
    let profile = HostThreadProfile { profile_id: "p1".to_owned(), revision: "3".to_owned(), prepared_dir: "/prepared/p1/codex/acc1".to_owned() };
    let revised = HostThreadProfile { revision: "4".to_owned(), ..profile.clone() };
    for (from, to) in [(None, Some(&profile)), (Some(&profile), None), (Some(&profile), Some(&revised))] {
        let decision = decide_session_restart(
            &DesiredSessionShape { profile_key: profile_key_of(to), ..shape() },
            &bound(DesiredSessionShape { profile_key: profile_key_of(from), ..shape() }),
            &capabilities(),
        );
        assert!(decision.restart);
        assert_eq!(decision.reasons, ["profile"]);
        assert!(decision.carry_resume_cursor);
    }
    assert_eq!(profile_key_of(None), "", "Global");
}

/// "a changed autocompact limit restarts with the cursor, but only for the models the session's CLI was told about"
#[test]
fn a_changed_autocompact_limit_restarts_with_the_cursor() {
    use AgentAdapterId::{Claude, Codex, Opencode};
    fn restarts(adapter: AgentAdapterId, from: &[(&str, i64)], to: &[(&str, i64)], name: &str) -> bool {
        let limits = |entries: &[(&str, i64)]| entries.iter().map(|(model, limit)| ((*model).to_owned(), *limit)).collect::<IndexMap<_, _>>();
        let on = |key: String| DesiredSessionShape { adapter, model_selection: model(name), auto_compact_key: key, ..shape() };
        let decision = decide_session_restart(
            &on(auto_compact_key_of(adapter, name, &limits(to))),
            &bound(on(auto_compact_key_of(adapter, "m1", &limits(from)))),
            &capabilities(),
        );
        assert!(decision.carry_resume_cursor, "never at the conversation's cost");
        decision.restart
    }
    assert!(restarts(Codex, &[], &[("m1", 500_000)], "m1"));
    assert!(restarts(Codex, &[("m1", 500_000)], &[], "m1"), "back to automatic");
    assert!(!restarts(Codex, &[], &[("m2", 500_000)], "m1"), "another model's limit");
    assert!(restarts(Codex, &[("m2", 500_000)], &[("m2", 500_000)], "m2"), "a switch to a model with its own limit");
    assert!(restarts(Claude, &[], &[("m2", 500_000)], "m1"), "Claude's subagents may run any model");
    assert!(!restarts(Claude, &[("m1", 1), ("m2", 2)], &[("m2", 2), ("m1", 1)], "m1"), "the order means nothing");
    assert!(!restarts(Opencode, &[], &[("m1", 500_000)], "m1"), "its shared server is recycled instead");
}

/// "a cwd change restarts with the resume cursor"
#[test]
fn a_cwd_change_restarts_with_the_resume_cursor() {
    let decision = decide_session_restart(&DesiredSessionShape { cwd: "/work/other".to_owned(), ..shape() }, &bound(shape()), &capabilities());
    assert!(decision.restart);
    assert!(decision.carry_resume_cursor);
}

/// "applies a model change live where the adapter can switch in session"
#[test]
fn applies_a_model_change_live_where_the_adapter_can_switch() {
    let decision = decide_session_restart(&DesiredSessionShape { model_selection: model("m2"), ..shape() }, &bound(shape()), &capabilities());
    assert!(!decision.restart);
}

/// "restarts and DROPS the cursor when the adapter cannot switch model in session"
#[test]
fn restarts_and_drops_the_cursor_when_the_adapter_cannot_switch_model() {
    let decision = decide_session_restart(
        &DesiredSessionShape { model_selection: model("m2"), ..shape() },
        &bound(shape()),
        &AdapterCapabilities { session_model_switch: SessionModelSwitch::Unsupported, ..capabilities() },
    );
    assert!(decision.restart);
    assert!(!decision.carry_resume_cursor);
}

/// "Claude compares the whole selection object, options included"
#[test]
fn claude_compares_the_whole_selection_object() {
    let claude = DesiredSessionShape { adapter: AgentAdapterId::Claude, ..shape() };
    let desired =
        DesiredSessionShape { model_selection: model_with("m1", "thinking", ProviderOptionSelectionValue::Boolean(true)), ..claude.clone() };
    let decision = decide_session_restart(&desired, &bound(claude), &capabilities());
    assert!(decision.restart);
    assert!(decision.carry_resume_cursor);
}

/// "other adapters ignore an options-only change"
#[test]
fn other_adapters_ignore_an_options_only_change() {
    let desired =
        DesiredSessionShape { model_selection: model_with("m1", "effort", ProviderOptionSelectionValue::String("high".to_owned())), ..shape() };
    let decision = decide_session_restart(&desired, &bound(shape()), &capabilities());
    assert!(!decision.restart);
}
