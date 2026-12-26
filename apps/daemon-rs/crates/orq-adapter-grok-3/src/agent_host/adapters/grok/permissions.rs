//! Port of apps/daemon/src/agent-host/adapters/grok/permissions.ts
//!
//! Grok adapter: approvals (spec §4.3, §4.4). Ported from T3 Code (MIT): `apps/server/src/provider/Layers/GrokAdapter.ts` and
//! `packages/shared/src/relaySigning.ts:5-17` (`stableStringify`).
//!
//! **Reality correction to the spec and to T3** (fixtures observation 8): CLI 1.0.34 advertises **all three** options, and `allow_always` is
//! **`options[0]`**:
//!
//! ```json
//! [{"optionId":"allow-edits-session","kind":"allow_always","name":"Yes, allow all edits during this session"},
//!  {"optionId":"allow-once",         "kind":"allow_once", "name":"Yes"},
//!  {"optionId":"reject-once",        "kind":"reject_once","name":"No, and tell Grok what to do differently"}]
//! ```
//!
//! So "pick `options[0]`" is a dangerous default, and selection must key on `kind`, never on index or on `name`. There is still no
//! `reject_always`. The option ids are stable strings, but the adapter echoes back the id it was **given**, never a constant.
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{PermissionOption, ToolCallUpdate};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, CanonicalRequestType};

/// Decision → the `optionId` to echo back, or `None` when the agent offered nothing usable, in which case the reply is
/// `{"outcome":{"outcome":"cancelled"}}`, the catch-all for "no option id is expressible", not just for a user cancellation.
///
/// | decision | first choice | fallback |
/// |---|---|---|
/// | `accept` | `allow_once` | - |
/// | `acceptForSession` | `allow_always` | `allow_once` |
/// | `acceptAlways` | (never surfaced) | `reject_once` |
/// | `decline` | `reject_once` | - |
/// | `cancel` | never calls this | - |
///
/// `acceptAlways` falls through to `reject_once` exactly as T3 does: there is no permanent grant on this surface.
pub fn select_permission_option_id(options: &[PermissionOption], decision: ApprovalDecision) -> Option<String> {
    todo!()
}

/// The key an "Always allow this session" grant is remembered under: the **operation**, not the tool call. Three rules, each load-bearing:
/// 1. the hashed object is exactly `{kind, title, command, input, locations}`. Keying on `toolCallId` would approve nothing (it changes per
///    invocation); keying on `kind` alone would approve every future command;
/// 2. a Bash `description` is **stripped**. Grok attaches a model-authored sentence to every `variant:"Bash"` rawInput and it varies run to
///    run for the same command, so the grant would silently never fire again;
/// 3. **no key at all** when there is neither a parsed command nor a non-empty `rawInput`: a generic title like `"Terminal"` cannot identify
///    an operation, so a grant on it would be a blanket session-wide approval. The grant is then not recorded and the next request asks again.
pub fn approval_grant_key(tool_call: &ToolCallUpdate) -> Option<String> {
    todo!()
}

/// The canonical request type of an approval. `_meta["x.ai/tool"].kind` is consulted first because it is Grok's own authoritative
/// discriminant and is finer-grained than ACP's `kind` (which reports a plain `write` as `edit` and an `enter_plan_mode` as `other`).
pub fn permission_request_type(tool_call: &ToolCallUpdate) -> CanonicalRequestType {
    todo!()
}

/// True for a tool call an `auto-accept-edits` thread answers itself.
pub fn is_edit_approval(tool_call: &ToolCallUpdate) -> bool {
    todo!()
}

/// A human-readable one-liner for the approval card, from what the request actually carries. Never the raw params: those can be a whole file.
pub fn permission_detail(tool_call: &ToolCallUpdate) -> String {
    todo!()
}
