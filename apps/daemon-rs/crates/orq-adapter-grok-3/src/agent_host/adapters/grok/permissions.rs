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
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{PermissionOptionKind, ToolKind};
use orq_adapter_grok_1::agent_host::adapters::grok::tool_output::{extract_tool_command, normalize_tool_kind, request_type_from_tool_kind};
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::xai_tool_meta;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, CanonicalRequestType};
use rt::{intl, json, sort, str16};
use serde_json::{Map, Value};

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
    let by_kind = |kind: PermissionOptionKind| {
        let option = options.iter().find(|option| option.kind == kind)?;
        json::non_empty(Some(str16::trim(&option.option_id))).map(str::to_owned)
    };
    match decision {
        ApprovalDecision::Accept => by_kind(PermissionOptionKind::AllowOnce),
        // `allow_always` IS advertised on 1.0.34; the fallback is kept because a future build may drop it again, and offering "Always allow this
        // session" that silently does nothing is worse than a one-shot allow plus the adapter's own session-scoped grant below.
        ApprovalDecision::AcceptForSession => by_kind(PermissionOptionKind::AllowAlways).or_else(|| by_kind(PermissionOptionKind::AllowOnce)),
        ApprovalDecision::AcceptAlways | ApprovalDecision::Decline => by_kind(PermissionOptionKind::RejectOnce),
        ApprovalDecision::Cancel | ApprovalDecision::Unknown(_) => None,
    }
}

/// Key order-independent, array order **kept** (so `locations` ordering is part of the identity). T3: `packages/shared/src/relaySigning.ts:5-17`.
fn stable_stringify(value: &Value) -> String {
    match value {
        Value::Array(items) => format!("[{}]", items.iter().map(stable_stringify).collect::<Vec<_>>().join(",")),
        Value::Object(record) => {
            let mut entries: Vec<(&String, &Value)> = record.iter().collect();
            sort::sort_by(&mut entries, |(a, _), (b, _)| intl::locale_compare(a, b));
            let entries: Vec<String> = entries.into_iter().map(|(key, entry)| format!("{}:{}", json::quote(key), stable_stringify(entry))).collect();
            format!("{{{}}}", entries.join(","))
        }
        scalar => json::stringify(scalar),
    }
}

fn title_of(tool_call: &ToolCallUpdate) -> Option<&str> {
    tool_call.title.as_ref()?.as_deref()
}

fn kind_of(tool_call: &ToolCallUpdate) -> Option<&str> {
    tool_call.kind.as_ref()?.as_ref().map(ToolKind::as_str)
}

/// The key an "Always allow this session" grant is remembered under: the **operation**, not the tool call. Three rules, each load-bearing:
/// 1. the hashed object is exactly `{kind, title, command, input, locations}`. Keying on `toolCallId` would approve nothing (it changes per
///    invocation); keying on `kind` alone would approve every future command;
/// 2. a Bash `description` is **stripped**. Grok attaches a model-authored sentence to every `variant:"Bash"` rawInput and it varies run to
///    run for the same command, so the grant would silently never fire again;
/// 3. **no key at all** when there is neither a parsed command nor a non-empty `rawInput`: a generic title like `"Terminal"` cannot identify
///    an operation, so a grant on it would be a blanket session-wide approval. The grant is then not recorded and the next request asks again.
pub fn approval_grant_key(tool_call: &ToolCallUpdate) -> Option<String> {
    let raw_input = tool_call.raw_input.as_ref();
    let title = title_of(tool_call);
    let command = extract_tool_command(raw_input, title);

    let mut operation_input = raw_input.cloned();
    if let Some(Value::Object(record)) = &mut operation_input
        && record.get("variant").and_then(Value::as_str) == Some("Bash")
    {
        json::delete(record, "description");
    }

    let has_input = json::record(raw_input).is_some_and(|record| !record.is_empty());
    if command.is_none() && !has_input {
        return None;
    }
    let mut key = Map::new();
    let fields = [
        ("kind", kind_of(tool_call).map(Value::from)),
        ("title", title.map(Value::from)),
        ("command", command.map(Value::from)),
        ("input", operation_input),
        ("locations", tool_call.locations.clone().filter(|locations| !locations.is_null())),
    ];
    key.extend(fields.into_iter().filter_map(|(name, value)| Some((name.to_owned(), value?))));
    Some(stable_stringify(&Value::Object(key)))
}

/// The canonical request type of an approval. `_meta["x.ai/tool"].kind` is consulted first because it is Grok's own authoritative
/// discriminant and is finer-grained than ACP's `kind` (which reports a plain `write` as `edit` and an `enter_plan_mode` as `other`).
pub fn permission_request_type(tool_call: &ToolCallUpdate) -> CanonicalRequestType {
    match xai_tool_meta(tool_call.meta.as_ref()).as_ref().map(|meta| meta.kind.as_str()) {
        Some("execute") => CanonicalRequestType::ExecCommandApproval,
        Some("read" | "list" | "search") => CanonicalRequestType::FileReadApproval,
        Some("write" | "edit") => CanonicalRequestType::FileChangeApproval,
        Some("enter_plan" | "exit_plan") => CanonicalRequestType::PermissionApproval,
        _ => request_type_from_tool_kind(normalize_tool_kind(kind_of(tool_call))),
    }
}

/// True for a tool call an `auto-accept-edits` thread answers itself.
pub fn is_edit_approval(tool_call: &ToolCallUpdate) -> bool {
    if let Some(meta) = xai_tool_meta(tool_call.meta.as_ref()) {
        return matches!(meta.kind.as_str(), "write" | "edit");
    }
    matches!(normalize_tool_kind(kind_of(tool_call)), Some("edit" | "delete" | "move"))
}

/// A human-readable one-liner for the approval card, from what the request actually carries. Never the raw params: those can be a whole file.
pub fn permission_detail(tool_call: &ToolCallUpdate) -> String {
    let title = title_of(tool_call);
    if let Some(command) = extract_tool_command(tool_call.raw_input.as_ref(), title) {
        return command;
    }
    let location = || json::get_str(tool_call.locations.as_ref()?, &["0", "path"]);
    json::non_empty(title.map(str16::trim)).or_else(|| json::non_empty(location())).unwrap_or("Tool call").to_owned()
}

#[cfg(test)]
#[path = "permissions_test.rs"]
mod permissions_test;
