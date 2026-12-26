//! Port of apps/daemon/src/agent-host/adapters/grok/plan.ts
//!
//! Grok adapter: plan mode and proposed plans (spec §4.5 Grok, §7.3's plan row). Ported from T3 Code (MIT):
//! `apps/server/src/provider/acp/XAiAcpExtension.ts:269-408` and `apps/server/src/provider/Layers/GrokAdapter.ts:233-272`.
//!
//! CLI 1.0.34 **declares** plan mode on every tool call (`"_meta":{"x.ai/tool":{"name":"enter_plan_mode","kind":"enter_plan",…}}`,
//! fixtures observation 15), so `kind` is the discriminant and T3's title heuristic only the fallback for a frame with no
//! `x.ai/tool` block.
//!
//! The plan is written to `$GROK_HOME/sessions/<percent-encoded-cwd>/<session-id>/plan.md`, with no `.grok` component at all, so
//! matching must be against `GROK_HOME` as the adapter set it, never against `~/.grok`.
use super::acp::generated::xai::XaiToolMetaKind;
use super::xai_meta::xai_tool_meta;
use indexmap::IndexSet;
use rt::json::record;
use rt::{Env, str16};
use serde_json::Value;

/// Returned when the agent exits plan mode without having written one.
pub const XAI_EMPTY_PLAN_MARKDOWN: &str = "# No plan written yet\n\n(The agent exited plan mode without writing a plan.)";

/// The reply to `_x.ai/exit_plan_mode`. **We abandon the native gate**: the plan is captured into Orquester's own proposed-plan row
/// and the agent is told to stop, or the turn hangs on a dialog nobody can see.
///
/// The response is a FLAT `{outcome, feedback}` (`07-plan-mode-exit-plan.ndjson`), unlike `session/request_permission`, whose
/// reply nests as `{outcome:{outcome:…}}`.
pub const XAI_EXIT_PLAN_FEEDBACK: &str =
    "The client captured your proposed plan. Stop here and wait for the user's feedback or implementation request in a later turn.";

/// Whose session plans a path is matched against.
#[derive(Clone, Debug, Default)]
pub struct PlanPathHost {
    /// `process.platform`: matching is case-insensitive on `win32` alone.
    pub platform: String,
    /// The child's environment, as the adapter built it, `GROK_HOME` included.
    pub env: Env,
}

fn normalize_path(value: &str) -> String {
    str16::trim(value).replace('\\', "/").trim_end_matches('/').to_owned()
}

fn has_traversal_segment(normalized: &str) -> bool {
    normalized.split('/').any(|segment| segment == "..")
}

/// Every prefix under which a session `plan.md` may legitimately live. The `GROK_HOME` entries come first because they are the ones
/// Orquester creates; the `~/.grok` ones remain for a `system`-identity thread.
fn plan_session_prefixes(host: &PlanPathHost) -> IndexSet<String> {
    let mut prefixes = IndexSet::new();
    let mut add = |root: Option<&str>, nested: bool| {
        let normalized = normalize_path(root.unwrap_or(""));
        if normalized.is_empty() {
            return;
        }
        prefixes.insert(if nested { format!("{normalized}/.grok/sessions/") } else { format!("{normalized}/sessions/") });
    };
    let env = |name: &str| host.env.get(name).map(String::as_str);
    // The managed account home, which is what §3.1 binds. Both layouts are accepted because `GROK_HOME` may point at either a
    // `.grok` dir or its parent depending on how the account was created.
    add(env("GROK_HOME"), false);
    add(env("GROK_HOME"), true);
    add(env("HOME"), true);
    add(env("USERPROFILE"), true);
    add(Some(&rt::os::homedir()), true);
    prefixes
}

/// True for a path that is genuinely a Grok session plan.
///
/// Deliberately does **not** match a workspace-local `docs/plan.md` or a repo-local `.grok/sessions/.../plan.md`: the adapter
/// promotes a match into a user-visible proposal, so a file the agent edits for unrelated reasons must not hijack that row.
fn is_plan_markdown_path(path: Option<&Value>, host: &PlanPathHost) -> bool {
    let Some(path) = path.and_then(Value::as_str) else {
        return false;
    };
    let normalized = str16::trim(path).replace('\\', "/");
    if normalized.is_empty() || has_traversal_segment(&normalized) {
        // `..` is a hard refusal, not a normalisation: without it, `$GROK_HOME/sessions/x/../../../workspace/plan.md` passes the
        // prefix test and becomes a path-confusion write primitive.
        return false;
    }
    let win32 = host.platform == "win32";
    let haystack = if win32 { normalized.to_lowercase() } else { normalized };
    if !haystack.ends_with("/plan.md") {
        return false;
    }
    plan_session_prefixes(host).into_iter().any(|prefix| {
        let needle = if win32 { prefix.to_lowercase() } else { prefix };
        // The layout is `<root>/sessions/<encoded-cwd>/<session-id>/plan.md`, so at least one intermediate directory is required:
        // a bare `<root>/sessions/plan.md` is not a session plan.
        haystack.strip_prefix(&needle).is_some_and(|rest| rest != "plan.md" && rest.ends_with("plan.md"))
    })
}

/// The parts of a tool call that can hold a plan write.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanToolCallInput<'a> {
    pub raw_input: Option<&'a Value>,
    pub content: Option<&'a Value>,
}

/// The plan markdown a tool call wrote, `""` when a plan write happened with an empty body (which resets the fallback without
/// emitting a row), or `None` when the call touched no plan at all.
///
/// Both shapes the captures produce are read: the `write` tool's `rawInput` (`{file_path, content}`) and the `tool_call_update`'s
/// `content[]` diff entry (`{type:"diff", path, newText}`).
pub fn plan_markdown_from_tool_call(input: PlanToolCallInput<'_>, host: &PlanPathHost) -> Option<String> {
    let mut saw_plan_write = false;
    let mut take = |text: Option<&Value>, path: Option<&Value>| -> Option<String> {
        let text = text.and_then(Value::as_str)?;
        if !is_plan_markdown_path(path, host) {
            return None;
        }
        saw_plan_write = true;
        rt::json::non_empty(Some(str16::trim(text))).map(str::to_owned)
    };

    if let Some(raw) = record(input.raw_input) {
        let path = ["file_path", "path", "target_file"].iter().find_map(|key| raw.get(*key).filter(|path| !path.is_null()));
        if let Some(found) = take(raw.get("content"), path) {
            return Some(found);
        }
    }
    for entry in input.content.and_then(Value::as_array).into_iter().flatten() {
        let Some(block) = record(Some(entry)) else { continue };
        if block.get("type").and_then(Value::as_str) != Some("diff") {
            continue;
        }
        if let Some(found) = take(block.get("newText"), block.get("path")) {
            return Some(found);
        }
    }
    saw_plan_write.then(String::new)
}

/// What plan mode reads off a tool call.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlanToolCallView<'a> {
    pub title: Option<&'a str>,
    pub status: Option<&'a str>,
    pub raw_input: Option<&'a Value>,
    /// The call's `_meta`.
    pub meta: Option<&'a Value>,
}

fn raw_variant<'a>(call: &PlanToolCallView<'a>) -> Option<&'a str> {
    record(call.raw_input)?.get("variant")?.as_str()
}

/// True for the tool call that ENTERS plan mode. `_meta["x.ai/tool"].kind === "enter_plan"` is authoritative; the title/`variant`
/// heuristic below is the fallback for a frame that carries no vendor meta.
fn is_enter_plan_tool_call(call: &PlanToolCallView<'_>) -> bool {
    if let Some(meta) = xai_tool_meta(call.meta) {
        return meta.kind == XaiToolMetaKind::EnterPlan;
    }
    let title = str16::trim(call.title.unwrap_or("")).to_lowercase();
    if title == "enter_plan_mode" || title == "plan: enter" || title == "plan mode entered" {
        return true;
    }
    if title.contains("enter_plan_mode") {
        return true;
    }
    raw_variant(call) == Some("EnterPlanMode")
}

/// True for the tool call that EXITS it.
fn is_exit_plan_tool_call(call: &PlanToolCallView<'_>) -> bool {
    if let Some(meta) = xai_tool_meta(call.meta) {
        return meta.kind == XaiToolMetaKind::ExitPlan;
    }
    let title = str16::trim(call.title.unwrap_or("")).to_lowercase();
    if title == "exit_plan_mode" || title == "plan: exit" {
        return true;
    }
    raw_variant(call) == Some("ExitPlanMode")
}

/// The next plan-mode flag. A **failed** `enter_plan_mode` must not leave the flag stuck on, and a merely `pending` one is not yet
/// a commitment.
pub fn next_plan_mode_active(active: bool, call: PlanToolCallView<'_>) -> bool {
    if is_exit_plan_tool_call(&call) && matches!(call.status, Some("completed" | "failed")) {
        return false;
    }
    if !is_enter_plan_tool_call(&call) {
        return active;
    }
    match call.status {
        Some("failed") => false,
        Some("completed" | "in_progress" | "inProgress") => true,
        _ => active,
    }
}

#[cfg(test)]
#[path = "plan_test.rs"]
mod plan_test;
