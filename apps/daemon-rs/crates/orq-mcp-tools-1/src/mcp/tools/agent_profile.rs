//! Port of apps/daemon/src/mcp/tools/agent-profile.ts
//!
//! Catalog family module `agent-profile` (unified MCP design 2026-10-15 §4 rows 38–39, §4.1, §7, §12.1): each agent CLI's own global
//! configuration: MCP servers, skills, plugins, plugin marketplaces, hooks, slash commands and the global instruction file
//! (docs/superpowers/specs/2026-09-28-agent-profile-design.md).
//!
//! - `get_agent_profile` (Read, `reads`): every CLI's summary; one CLI's items; one item; the instruction file (paged); a
//!   marketplace's plugins.
//! - `edit_agent_profile` (Admin `agent-profile`, `agent-profile-editing`): a batch of ≤ 10 changes under ONE approval card for chat
//!   callers: every action, `import_scan` included (network egress to an arbitrary URL); never grantable; never for workflow-owned
//!   chats (the gate). The card, its validation and its pins: `agent_profile_preview.rs`.
//!
//! Every tool reaches the daemon's agent-profile routes through `DaemonApi` only. Secret values (an MCP server's env and headers) are
//! WRITE-ONLY: never returned, quoted or logged; a view names keys only (`{key, set: true}`), rebuilt here from the key alone whatever
//! the daemon sent. Chat callers may leave a value to the user (`{ask: true}`): it is typed in the card and goes from the card's answer
//! to the write, never through the agent. Every result is bounded below the 60 000-byte cap and says what it cut.
use orq_mcp_1::mcp::result::MAX_RESULT_BYTES;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

/// What a profile tool plans its result to: the cap less room for ok()'s own framing and a few keys added last.
const PROFILE_RESULT_BUDGET: i64 = MAX_RESULT_BYTES - 4_000;
/// The longest description, warning or note a row carries, in code points.
const MAX_ROW_TEXT: i64 = 300;
const MAX_NOTE_TEXT: i64 = 500;
/// A skill's other files listed by get_agent_profile {itemId}.
const MAX_SKILL_FILES: usize = 200;
const MAX_SECRET_VALUE_CHARS: usize = 16_384;
const MAX_PATH_CHARS: usize = 4_096;
const MAX_TEXT_CHARS: usize = 4 * 1024 * 1024;
/// Changes one edit_agent_profile call may carry (one card).
pub const MAX_PROFILE_CHANGES: usize = 10;

fn get_agent_profile() -> AnyOrquesterTool {
    todo!()
}

fn edit_agent_profile() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_agent_profile(), edit_agent_profile()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn agent_profile_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
