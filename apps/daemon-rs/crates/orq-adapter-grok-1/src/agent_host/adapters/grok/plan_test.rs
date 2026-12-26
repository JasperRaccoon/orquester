//! Port of apps/daemon/src/agent-host/adapters/grok/plan.test.ts
//!
//! Plan detection: the `$GROK_HOME` path matcher (T3's `~/.grok` regex cannot match a managed home) and the declared plan-mode
//! discriminant.
use super::*;
use serde_json::json;

const GROK_HOME: &str = "/var/lib/orquester/daemon/agent-accounts/grok/<account-id>/home";

fn host_with(platform: &str, env: &[(&str, &str)]) -> PlanPathHost {
    PlanPathHost { platform: platform.into(), env: env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect() }
}
fn host() -> PlanPathHost {
    host_with("linux", &[("GROK_HOME", GROK_HOME), ("HOME", "/var/lib/orquester")])
}
fn real_plan_path() -> String {
    format!("{GROK_HOME}/sessions/%2Fvar%2Flib%2Fworkspace/01a0c1a4-d265-7c63-825d-4896587d488c/plan.md")
}

fn from_raw(raw_input: Value, owner: &PlanPathHost) -> Option<String> {
    plan_markdown_from_tool_call(PlanToolCallInput { raw_input: Some(&raw_input), content: None }, owner)
}
fn plan_at(path: impl Into<Value>, owner: &PlanPathHost) -> Option<String> {
    from_raw(json!({ "file_path": path.into(), "content": "# Plan" }), owner)
}
fn a_plan() -> Option<String> {
    Some("# Plan".into())
}

/// a workspace plan.md never matches
#[test]
fn a_workspace_plan_never_matches() {
    assert_eq!(plan_at("/work/project/docs/plan.md", &host()), None);
    assert_eq!(plan_at("/work/project/.grok/sessions/a/b/plan.md", &host()), None);
}

/// a `..` segment is refused outright, not normalised
#[test]
fn a_parent_segment_is_refused_outright() {
    assert_eq!(
        plan_at(format!("{GROK_HOME}/sessions/x/../../../workspace/plan.md"), &host()),
        None,
        "otherwise the prefix test becomes a path-confusion write primitive"
    );
}

/// at least one intermediate directory is required
#[test]
fn at_least_one_intermediate_directory_is_required() {
    assert_eq!(plan_at(format!("{GROK_HOME}/sessions/plan.md"), &host()), None);
    assert_eq!(plan_at(format!("{GROK_HOME}/sessions/a/plan.md"), &host()), a_plan());
}

/// a non-plan file under the sessions dir does not match
#[test]
fn a_non_plan_file_under_the_sessions_dir_does_not_match() {
    assert_eq!(plan_at(format!("{GROK_HOME}/sessions/a/b/notes.md"), &host()), None);
    assert_eq!(plan_at(format!("{GROK_HOME}/sessions/a/b/plan.md.bak"), &host()), None);
}

/// a `~/.grok` layout still matches, for a system-identity thread
#[test]
fn a_dot_grok_layout_still_matches() {
    let system_host = host_with("linux", &[("HOME", "/home/dev")]);
    assert_eq!(plan_at("/home/dev/.grok/sessions/a/b/plan.md", &system_host), a_plan());
}

/// matching is case-insensitive only on win32
#[test]
fn matching_is_case_insensitive_only_on_win32() {
    let win = host_with("win32", &[("GROK_HOME", "C:/Users/dev/.grok")]);
    assert_eq!(plan_at("C:\\Users\\Dev\\.grok\\sessions\\a\\b\\PLAN.MD", &win), a_plan());
    assert_eq!(plan_at(format!("{}/sessions/a/b/plan.md", GROK_HOME.to_uppercase()), &host()), None);
}

/// both GROK_HOME layouts are accepted
#[test]
fn both_grok_home_layouts_are_accepted() {
    assert_eq!(plan_at(format!("{GROK_HOME}/sessions/a/b/plan.md"), &host()), a_plan());
    assert_eq!(plan_at(format!("{GROK_HOME}/.grok/sessions/a/b/plan.md"), &host()), a_plan());
}

/// a non-string path is never a plan
#[test]
fn a_non_string_path_is_never_a_plan() {
    assert_eq!(from_raw(json!({ "content": "# Plan" }), &host()), None);
    assert_eq!(plan_at(7, &host()), None);
}

/// the plan markdown is read from the write tool's rawInput
#[test]
fn the_plan_is_read_from_the_write_tools_raw_input() {
    assert_eq!(from_raw(json!({ "file_path": real_plan_path(), "content": "# Plan\n" }), &host()), a_plan());
}

/// the plan markdown is read from a diff content entry
#[test]
fn the_plan_is_read_from_a_diff_content_entry() {
    let content = json!([{ "type": "diff", "path": real_plan_path(), "oldText": "", "newText": "# Plan\n" }]);
    assert_eq!(plan_markdown_from_tool_call(PlanToolCallInput { raw_input: None, content: Some(&content) }, &host()), a_plan());
}

/// an empty plan write resets the fallback without proposing anything
#[test]
fn an_empty_plan_write_resets_the_fallback() {
    assert_eq!(from_raw(json!({ "file_path": real_plan_path(), "content": "  " }), &host()), Some(String::new()));
}

fn enter_meta() -> Value {
    json!({ "x.ai/tool": { "version": 1, "name": "enter_plan_mode", "kind": "enter_plan", "namespace": "grok_build", "label": "Enter Plan Mode", "read_only": true } })
}
fn exit_meta() -> Value {
    json!({ "x.ai/tool": { "version": 1, "name": "exit_plan_mode", "kind": "exit_plan", "namespace": "grok_build", "label": "Exit Plan Mode", "read_only": true } })
}

/// plan mode is DECLARED by _meta['x.ai/tool'].kind, not matched on a title
#[test]
fn plan_mode_is_declared_by_the_vendor_kind() {
    let (enter, exit) = (enter_meta(), exit_meta());
    let call = |title, meta| PlanToolCallView { status: Some("completed"), title: Some(title), meta: Some(meta), raw_input: None };
    assert!(next_plan_mode_active(false, call("anything at all", &enter)));
    assert!(!next_plan_mode_active(true, call("anything at all", &exit)));
    // The vendor kind wins over a misleading title.
    assert!(!next_plan_mode_active(false, call("enter_plan_mode", &exit)));
}

/// the title heuristic is the fallback when no vendor meta is present
#[test]
fn the_title_heuristic_is_the_fallback() {
    let titled = |title| PlanToolCallView { status: Some("completed"), title: Some(title), ..Default::default() };
    assert!(next_plan_mode_active(false, titled("Plan: Enter")));
    assert!(next_plan_mode_active(false, titled("plan mode entered")));
    let raw_input = json!({ "variant": "EnterPlanMode" });
    assert!(next_plan_mode_active(false, PlanToolCallView { status: Some("completed"), raw_input: Some(&raw_input), ..Default::default() }));
    assert!(!next_plan_mode_active(false, titled("Write `/tmp/a`")));
}

/// a FAILED enter_plan_mode must not leave the flag stuck on
#[test]
fn a_failed_enter_plan_mode_does_not_leave_the_flag_on() {
    let (enter, exit) = (enter_meta(), exit_meta());
    let call = |meta, status| PlanToolCallView { meta: Some(meta), status: Some(status), ..Default::default() };
    assert!(next_plan_mode_active(false, call(&enter, "completed")));
    assert!(!next_plan_mode_active(true, call(&enter, "failed")));
    assert!(!next_plan_mode_active(false, call(&enter, "pending")));
    assert!(!next_plan_mode_active(true, call(&exit, "completed")));
    assert!(next_plan_mode_active(true, PlanToolCallView { title: Some("Read `/x`"), ..Default::default() }), "an unrelated call changes nothing");
}
