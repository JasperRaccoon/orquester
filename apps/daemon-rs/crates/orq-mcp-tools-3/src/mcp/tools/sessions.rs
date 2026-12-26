//! Port of apps/daemon/src/mcp/tools/sessions.ts
//!
//! Catalog family module `sessions` (Sessions: reads and lifecycle): list_sessions, get_session, read_transcript, get_turn_diff,
//! update_session, control_session (unified MCP design 2026-10-15 §4 rows 4–6, 8, 11, 12; §4.1; §5; §13 a–c). `create_session` is the
//! conversation family's (`messages.rs`).
//!
//! The scope claim of a session-addressed call, content rights (§5.2, §13 a), the chat result frame (§4.3) and the boundary cards
//! (§7.1) are shared with every session-addressed family (`session_access.rs`).
use orq_api_agent_chat_13::api_pkg::agent_chat::RUNTIME_MODES;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;
use zod::z;

/// The most running tabs a project may hold before a tool opens another (`create_session`, `fork_session`; spec §5.6).
pub const MAX_RUNNING_SESSIONS_PER_PROJECT: usize = 24;

zod::schema! {
    /// A permission mode, as create_session and update_session take it (also the session tools' thread_create / delegate_task). Reads
    /// as a `RuntimeMode`.
    pub static RUNTIME_MODE_SCHEMA = z::enum_(RUNTIME_MODES.iter().map(|mode| mode.as_str()));
    /// Model options by id, as create_session and update_session take them (also the session tools' thread_create / delegate_task).
    /// Reads as an `IndexMap<String, ProviderOptionSelectionValue>`.
    pub static OPTIONS_SCHEMA = z::record_of(z::union([z::string(), z::boolean()])).describe("By id, e.g. {\"effort\":\"high\"}; `effort` works for every agent.");
    /// The session a call names (§9.5: shared field texts stay short).
    pub static SESSION_ID_FIELD = z::string().min(1).describe("The session id (list_sessions).");
}

/// The most children get_session lists; `childrenOmitted` counts the rest.
const MAX_LINEAGE_CHILDREN: usize = 50;

/// read_transcript's ceiling: the budget covers the whole result in UTF-8 bytes (`transcript.rs`), 5 000 under `ok()`'s 60 000-byte cap
/// (`result.rs`).
const MAX_TRANSCRIPT_CHARS: i64 = 55_000;
const TRUNCATED_HINT: &str = "Shed to fit maxChars: reasoning, then tool detail, then the oldest rows (coveredTurns says which turns are left). Raise maxChars (max 55000), include less, or use get_turn_diff for one turn's file changes.";
/// get_session sheds subagent rows too when its detail would pass the cap (`views.rs`), so this promises no full roster.
const SUBAGENTS_TRIMMED_HINT: &str = "The subagent list was trimmed too; get_session may list more of it.";

/// The room get_turn_diff's file list always has in the result, in JSON bytes, however big the diff: a turn that regenerated thousands
/// of files would otherwise leave the diff nothing, or push the result past the cap. A diff that leaves more unused (a 400-file rename
/// is almost all file list) gives the list that room instead.
const MIN_DIFF_FILES_BYTES: i64 = 20_000;

const OWN_CHILDREN_UPDATE: &str = "update_session changes only this chat's own title, or the chats this chat created (create_session, fork_session).";

/// How long a rewind waits for the host to finish the rewind it accepted.
const REWIND_WAIT_MS: i64 = 10_000;
/// How long that wait goes without reading the thread again when no bus event about the session wakes it first: a rewind's failure row
/// moves nothing on the session's summary, so no event may ever announce it.
const REWIND_RECHECK_MS: i64 = 1_000;
/// What §5.5 step 6 appends, as an `error` activity, for any rewind that failed (`orchestrator.rs` `revert_effect`).
const REVERT_FAILED_ACTIVITY_KIND: &str = "checkpoint.revert.failed";

rt::string_enum! {
    /// control_session's `action`.
    enum ControlAction {
        Interrupt = "interrupt",
        StopTask = "stop_task",
        StopProcess = "stop_process",
        Compact = "compact",
        Rewind = "rewind",
        Close = "close",
    }
}

impl ControlAction {
    /// Spec §4.1: acts only on the caller's own children (lineage parent + `agent_created`, §13 c).
    const fn own_child_only(self) -> bool {
        matches!(self, Self::StopProcess | Self::Compact | Self::Rewind | Self::Close)
    }

    /// Changes the conversation or the tab (refused while planning); interrupt and stops only stop work.
    const fn changes_data(self) -> bool {
        matches!(self, Self::Compact | Self::Rewind | Self::Close)
    }

    /// The action as a card says it: "wants to … the chat".
    const fn verb(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::StopTask => "stop a background task of",
            Self::StopProcess => "stop the agent process of",
            Self::Compact => "compact the context of",
            Self::Rewind => "rewind",
            Self::Close => "close",
        }
    }
}

fn list_sessions_tool() -> AnyOrquesterTool {
    todo!()
}

fn get_session() -> AnyOrquesterTool {
    todo!()
}

fn read_transcript() -> AnyOrquesterTool {
    todo!()
}

fn get_turn_diff() -> AnyOrquesterTool {
    todo!()
}

fn update_session() -> AnyOrquesterTool {
    todo!()
}

fn control_session() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> =
        Rc::from([list_sessions_tool(), get_session(), read_transcript(), get_turn_diff(), update_session(), control_session()]);
}

/// This family in the catalog (`catalog/mod.rs`), in catalog order: every call returns the same tools.
pub fn sessions_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
