//! Port of apps/daemon/src/mcp/fixtures.ts
//!
//! TS's `over` argument is struct update here: `ThreadHead { title: "x".into(), ..head() }`, or a `let mut` for a flattened field
//! (`let mut s = chat_summary(); s.latest_turn = None;`).
use orq_api_5::api_pkg::{RegistryKind, SessionActivity, SessionActivityState, SessionAttention, SessionStatus, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHomeKind, AgentAdapterId, AgentChatSessionSummaryFields, LatestTurnSummary, ModelSelection, PendingRequests, ProviderOptionSelection, RuntimeMode,
    RuntimeSubagent, RuntimeSubagentAgentKind, RuntimeSubagentKind, RuntimeSubagentStatus, SubagentUsage, TaskRunHandles, TaskWorkflowPhase,
    ThreadActivityItem, ThreadActivityTone, ThreadHead, ThreadMessageItem, ThreadMessageRole, ThreadSessionState, ThreadSessionStatus, ThreadSnapshotPayload,
    Turn, TurnState,
};
use serde_json::Value;
use std::cell::Cell;
use std::rc::Rc;

thread_local! {
    static COUNTER: Cell<i64> = const { Cell::new(0) };
}

/// The next number of the module-wide counter (per thread: a test's own).
fn next() -> i64 {
    COUNTER.set(COUNTER.get() + 1);
    COUNTER.get()
}

/// Deterministic, strictly increasing ISO stamps: 2026-09-22T00:00:<n>Z.
pub fn stamp(n: i64) -> String {
    rt::date::iso(rt::date::utc(2026, 8, 22, 0, 0, n, 0))
}

/// A finished, unseen chat tab `c1`.
pub fn chat_summary() -> SessionSummary {
    SessionSummary {
        id: "c1".into(),
        kind: RegistryKind::AgentChat,
        ref_id: "claude".into(),
        title: "Claude Code".into(),
        project_path: "/w/acme/api".into(),
        cwd: "/w/acme/api".into(),
        cols: 0,
        rows: 0,
        status: SessionStatus::Running,
        order: 1,
        created_at: stamp(0),
        activity: Some(SessionActivity {
            state: SessionActivityState::Idle,
            attention: Some(SessionAttention::Finished),
            last_output_at: None,
            needs_attention_at: Some(Some(stamp(1))),
        }),
        chat: AgentChatSessionSummaryFields {
            chat_session_status: Some(ThreadSessionStatus::Ready),
            latest_turn: Some(Some(LatestTurnSummary {
                turn_id: Some("t1".into()),
                state: TurnState::Completed,
                started_at: Some(stamp(0)),
                completed_at: Some(stamp(1)),
                origin: rt::Origin::new(),
            })),
            has_pending_approvals: Some(false),
            has_pending_user_input: Some(false),
            has_actionable_proposed_plan: Some(false),
            background_liveness: Some(None),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// An idle bash tab `t1`.
pub fn shell_summary() -> SessionSummary {
    SessionSummary {
        id: "t1".into(),
        kind: RegistryKind::Shell,
        ref_id: "bash".into(),
        title: "bash".into(),
        project_path: "/w/acme/api".into(),
        cwd: "/w/acme/api".into(),
        cols: 80,
        rows: 24,
        status: SessionStatus::Running,
        order: 2,
        created_at: stamp(0),
        activity: Some(SessionActivity { state: SessionActivityState::Idle, attention: None, last_output_at: None, needs_attention_at: Some(None) }),
        ..Default::default()
    }
}

/// Thread `c1`'s head.
pub fn head() -> ThreadHead {
    ThreadHead {
        id: "c1".into(),
        project_path: "/w/acme/api".into(),
        cwd: "/w/acme/api".into(),
        title: "Claude Code".into(),
        adapter: AgentAdapterId::Claude,
        ref_id: "claude".into(),
        account_id: String::new(),
        home: AccountHomeKind::System,
        model_selection: ModelSelection {
            instance_id: None,
            model: "claude-fable-5-1[1m]".into(),
            options: Some(vec![ProviderOptionSelection { id: "effort".into(), value: "high".into(), origin: rt::Origin::new() }]),
            origin: rt::Origin::new(),
        },
        runtime_mode: RuntimeMode::FullAccess,
        session: ThreadSessionState::new(ThreadSessionStatus::Ready),
        turn_count: 1,
        seq: 10,
        continue_after_restart: None,
        crash_resumed_turn: None,
        pending_wake: None,
        background_work_live: false,
        auto_continues: None,
        resume_goal_after_restart: false,
        goal_held_for_handover: false,
        lineage: None,
        fork_strategy: None,
        profile_id: None,
        box_id: None,
        created_at: stamp(0),
        updated_at: stamp(1),
        origin: rt::Origin::new(),
    }
}

/// A message of turn `t1`, stamped with the next number.
pub fn message(role: ThreadMessageRole, text: &str) -> ThreadMessageItem {
    let n = next();
    ThreadMessageItem { turn_id: Some("t1".into()), ..ThreadMessageItem::new(format!("{role}:{n}"), role, text, stamp(n)) }
}

/// An `info` activity of turn `t1`, stamped with the next number.
pub fn activity(activity_kind: &str, payload: Value) -> ThreadActivityItem {
    let n = next();
    ThreadActivityItem {
        turn_id: Some("t1".into()),
        ..ThreadActivityItem::new(format!("{activity_kind}:{n}"), ThreadActivityTone::Info, activity_kind, payload, stamp(n))
    }
}

/// The completed turn `t1`.
pub fn turn() -> Turn {
    Turn { turn_count: Some(1), started_at: Some(stamp(0)), completed_at: Some(stamp(1)), ..Turn::new(Some("t1".into()), TurnState::Completed, stamp(0)) }
}

/// Thread `c1` with one turn and no items.
pub fn snapshot() -> ThreadSnapshotPayload {
    ThreadSnapshotPayload {
        head: head(),
        items: Vec::new(),
        turns: vec![turn()],
        checkpoints: Vec::new(),
        pending: PendingRequests { approvals: Vec::new(), user_inputs: Vec::new(), origin: rt::Origin::new() },
        roster: Vec::new(),
        seq: 10,
        history: None,
        goal: None,
        answered_approvals: None,
        answered_questions: None,
        omitted_agent_ids: None,
        origin: rt::Origin::new(),
    }
}

/// A roster row as the host folds it, every field present.
pub fn roster_agent(id: &str) -> RuntimeSubagent {
    RuntimeSubagent {
        id: id.into(),
        kind: RuntimeSubagentKind::Subagent,
        agent_kind: RuntimeSubagentAgentKind::Agent,
        title: id.into(),
        role: None,
        model: Some("sonnet".into()),
        effort: None,
        status: RuntimeSubagentStatus::Completed,
        activation_count: 1,
        usage: None,
        progress: None,
        last_tool_name: None,
        result: None,
        error: None,
        output_file: None,
        exit_code: None,
        is_backgrounded: Some(false),
        left_running: None,
        parent_agent_id: None,
        agent_index: None,
        phase_index: None,
        phase_title: None,
        attempt: None,
        workflow_name: None,
        phases: Vec::new(),
        run_handles: None,
        recent_activity: Vec::new(),
        first_seen_at: stamp(0),
        started_at: Some(stamp(0)),
        completed_at: None,
        updated_at: stamp(0),
        origin: rt::Origin::new(),
    }
}

/// Roster row `task-<i>` with its free texts filled; `text` supplies its title, progress and error.
pub fn roster_row(i: i64, status: RuntimeSubagentStatus, text: impl Fn(&str) -> String) -> Rc<RuntimeSubagent> {
    Rc::new(RuntimeSubagent {
        title: text("Title"),
        effort: Some("high".into()),
        status,
        progress: Some(text("Progress")),
        last_tool_name: Some("Read".into()),
        error: Some(text("Error")),
        attempt: Some(1),
        first_seen_at: stamp(i),
        started_at: Some(stamp(i)),
        completed_at: (status != RuntimeSubagentStatus::Running).then(|| stamp(i + 1)),
        updated_at: stamp(i + 1),
        ..roster_agent(&format!("task-{i}"))
    })
}

/// The workflow run's coordinator task id in [`workflow_roster`].
pub const WF: &str = "wf-7";

/// A Claude workflow run as the roster folds it, between two direct subagents: its coordinator (the run's whole usage, two declared
/// phases, run handles with host paths) and three agents: slot 1 completed on its second attempt, slot 2 failed, slot 3 still running
/// in phase 2. `task-late` was first seen between the members.
pub fn workflow_roster() -> Vec<Rc<RuntimeSubagent>> {
    let member = |slot: i64, phase: i64| RuntimeSubagent {
        kind: RuntimeSubagentKind::WorkflowAgent,
        parent_agent_id: Some(WF.into()),
        agent_index: Some(slot),
        phase_index: Some(phase),
        phase_title: Some(if phase == 1 { "Analyze" } else { "Synthesize" }.into()),
        attempt: Some(1),
        first_seen_at: stamp(10 + slot),
        started_at: Some(stamp(10 + slot)),
        ..roster_agent(&format!("{WF}:wf:{slot}"))
    };
    let usage = |total_tokens, input_tokens, tool_uses, duration_ms| {
        Some(SubagentUsage { total_tokens, input_tokens, tool_uses: Some(tool_uses), duration_ms: Some(duration_ms), ..Default::default() })
    };
    let phase = |index, title: &str| TaskWorkflowPhase { index, title: title.into(), origin: rt::Origin::new() };
    [
        RuntimeSubagent {
            title: "Explore the repo".into(),
            status: RuntimeSubagentStatus::Completed,
            first_seen_at: stamp(1),
            completed_at: Some(stamp(2)),
            ..roster_agent("task-early")
        },
        RuntimeSubagent {
            kind: RuntimeSubagentKind::Workflow,
            agent_kind: RuntimeSubagentAgentKind::Background,
            title: "Audit the frame pipeline".into(),
            status: RuntimeSubagentStatus::Running,
            workflow_name: Some("frame-audit".into()),
            model: None,
            phases: vec![phase(1, "Analyze"), phase(2, "Synthesize")],
            run_handles: Some(TaskRunHandles {
                run_id: Some("run-3f9a".into()),
                script_path: Some("/home/u/.claude/workflows/frame-audit.js".into()),
                transcript_dir: Some("/home/u/.claude/projects/p/wf-7".into()),
                ..Default::default()
            }),
            usage: usage(90_000, None, 41, 120_000),
            first_seen_at: stamp(10),
            started_at: Some(stamp(10)),
            ..roster_agent(WF)
        },
        RuntimeSubagent {
            title: "analyze:fframes".into(),
            attempt: Some(2),
            status: RuntimeSubagentStatus::Completed,
            result: Some("Found 3 dropped frames in decoder.ts".into()),
            usage: usage(30_000, Some(20_000), 12, 40_000),
            completed_at: Some(stamp(20)),
            ..member(1, 1)
        },
        RuntimeSubagent { title: "Check the CI logs".into(), status: RuntimeSubagentStatus::Running, first_seen_at: stamp(12), ..roster_agent("task-late") },
        RuntimeSubagent {
            title: "analyze:audio".into(),
            status: RuntimeSubagentStatus::Failed,
            error: Some("Timed out reading the capture".into()),
            usage: usage(12_000, None, 5, 60_000),
            completed_at: Some(stamp(21)),
            ..member(2, 1)
        },
        RuntimeSubagent {
            title: "synthesize:report".into(),
            status: RuntimeSubagentStatus::Running,
            last_tool_name: Some("Read".into()),
            progress: Some("Merging findings".into()),
            usage: usage(8_000, None, 3, 9_000),
            ..member(3, 2)
        },
    ]
    .map(Rc::new)
    .into()
}

/// The fixtures as JSON, each with TS's `over` spread on it, and what the daemon's routes answer in the session tools' tests.
pub mod json {
    use super::{ThreadMessageRole, stamp};
    use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadItem;
    use orq_contracts_1::mcp::daemon_api_contract::DaemonResponse;
    use rt::json;
    use serde::Serialize;
    use serde_json::{Value, json};

    /// `{ ...base, ...over }`.
    pub fn with(base: impl Serialize, over: Value) -> Value {
        json::with(json::to_value(&base), over)
    }

    pub fn chat(over: Value) -> Value {
        with(super::chat_summary(), over)
    }

    pub fn snapshot(over: Value) -> Value {
        with(super::snapshot(), over)
    }

    pub fn head(over: Value) -> Value {
        with(super::head(), over)
    }

    pub fn turn(over: Value) -> Value {
        with(super::turn(), over)
    }

    pub fn message(role: ThreadMessageRole, text: &str, over: Value) -> Value {
        with(ThreadItem::from(super::message(role, text)), over)
    }

    pub fn activity(kind: &str, payload: Value, over: Value) -> Value {
        with(ThreadItem::from(super::activity(kind, payload)), over)
    }

    /// `GET /api/registry`: Claude, and Grok turned off.
    pub fn registry() -> Value {
        json!({ "shells": [], "ides": [], "fileExplorers": [], "browsers": [], "agents": [
            { "id": "claude", "kind": "agent", "name": "Claude Code", "bin": ["claude"], "enabled": true, "installState": "idle", "chat": { "adapter": "claude" } },
            { "id": "grok", "kind": "agent", "name": "Grok Build", "bin": ["grok"], "enabled": false, "installState": "idle", "chat": { "adapter": "grok" } }
        ] })
    }

    /// `GET /api/agent/providers`: Claude, with three models.
    pub fn providers() -> Value {
        json!({ "hostInstanceId": "h", "providers": [{ "id": "claude", "refIds": ["claude"], "installed": true, "version": "2", "status": "ready",
            "auth": { "status": "authenticated" }, "checkedAt": stamp(0), "slashCommands": [], "skills": [],
            "capabilities": { "sessionModelSwitch": "in-session", "supportsConversationRollback": true, "showPlanModeToggle": true, "reportsContextWindow": true,
                "compaction": { "type": "slash-command", "command": "/compact" } },
            "models": [
                { "slug": "default", "name": "Default", "isDefault": true, "capabilities": { "optionDescriptors": [
                    { "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] }
                ] } },
                { "slug": "haiku", "name": "Haiku", "capabilities": null },
                // Not the default, and it takes options: an options-only change on it must keep it. (haiku takes none.)
                { "slug": "opus", "name": "Opus", "capabilities": { "optionDescriptors": [
                    { "id": "effort", "label": "Effort", "type": "select", "options": [{ "id": "low", "label": "Low" }, { "id": "medium", "label": "Medium", "isDefault": true }, { "id": "high", "label": "High" }] },
                    { "id": "thinking", "label": "Thinking", "type": "boolean" }
                ] } }
            ] }] })
    }

    /// `GET /api/agent-accounts`: one of Claude and one of Codex, each its default.
    pub fn accounts() -> Value {
        json!({ "accounts": [
            { "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": null, "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) },
            { "id": "acc-2", "agent": "codex", "label": "e@x.io", "email": "e@x.io", "plan": null, "needsReauth": false, "createdAt": stamp(0), "importedAt": stamp(0) }
        ], "defaults": { "claude": "acc-1", "codex": "acc-2", "grok": null } })
    }

    /// `session` (or a head) in the project at `project_path`.
    pub fn place(project_path: &str, session: Value) -> Value {
        with(session, json!({ "projectPath": project_path, "cwd": project_path }))
    }

    /// `GET …/thread` answering `snap`, its head in the project at `project_path`.
    pub fn thread(project_path: &str, snap: Value) -> DaemonResponse {
        let head = place(project_path, snap["head"].clone());
        DaemonResponse { status: 200, body: json!({ "kind": "snapshot", "thread": with(snap, json!({ "head": head })) }) }
    }
}
