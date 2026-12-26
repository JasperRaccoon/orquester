//! Port of apps/daemon/src/agent-host/orchestration/validate.ts
//!
//! Command-body validation (spec §4.1 "Input bounds", §6.2).
//!
//! The §4.1 rules are enforced **here**, in orchestration, so no adapter can forget them: the bounds are stated once in the agent-chat
//! contracts and checked once on the way in. Everything in this module is pure.
//!
//! `Option<&Value>` is TS's `unknown`: `None` is `undefined`, as `body.get("field")` gives it. Every refusal is an `INVALID_COMMAND`
//! [`AgentChatCommandError`], which `?` turns into an `rt::Error`.
use super::errors::{AgentChatCommandError, invalid_command};
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ApprovalDecision, AttachmentRef, CompactCommandIdle, ComposerContextRecord, InteractionMode, MAX_TURN_ATTACHMENTS, MAX_TURN_FILE_BYTES,
    MAX_TURN_IMAGE_BYTES, MAX_TURN_INPUT_CHARS, ModelSelection, ProviderOptionSelection, ProviderOptionSelectionValue, RUNTIME_MODES, RuntimeMode,
    SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES,
};
use rt::str16;
use serde_json::{Map, Value};

/// This module's result: the refusal, typed.
pub type ValidationResult<T> = Result<T, AgentChatCommandError>;

/// A command's body; anything but an object is an empty one.
pub fn require_body(value: Value) -> Map<String, Value> {
    if let Value::Object(body) = value { body } else { Map::new() }
}

/// Every §6.2 command carries the client-minted idempotency key.
pub fn require_command_id(body: &Map<String, Value>) -> ValidationResult<String> {
    let Some(command_id) = body.get("commandId").and_then(Value::as_str).filter(|id| !str16::trim(id).is_empty()) else {
        return Err(invalid_command("commandId is required."));
    };
    if str16::len(command_id) > 200 {
        return Err(invalid_command("commandId is too long."));
    }
    Ok(command_id.to_owned())
}

/// `field` names the value in the refusal; default `runtimeMode`.
pub fn parse_runtime_mode(value: Option<&Value>, field: Option<&str>) -> ValidationResult<RuntimeMode> {
    value.and_then(Value::as_str).and_then(RuntimeMode::from_name).ok_or_else(|| {
        let modes: Vec<&str> = RUNTIME_MODES.iter().map(|mode| mode.as_str()).collect();
        invalid_command(format!("{} must be one of {}.", field.unwrap_or("runtimeMode"), modes.join(", ")))
    })
}

/// Absent: `default`.
pub fn parse_interaction_mode(value: Option<&Value>) -> ValidationResult<InteractionMode> {
    let Some(value) = value else { return Ok(InteractionMode::Default) };
    value.as_str().and_then(InteractionMode::from_name).ok_or_else(|| invalid_command("interactionMode must be 'default' or 'plan'."))
}

/// `/approval`'s `decision`.
pub fn parse_approval_decision(value: Option<&Value>) -> ValidationResult<ApprovalDecision> {
    value
        .and_then(Value::as_str)
        .and_then(ApprovalDecision::from_name)
        .ok_or_else(|| invalid_command("decision must be one of accept, acceptForSession, acceptAlways, decline, cancel."))
}

fn parse_option(option: &Value, field: &str) -> ValidationResult<ProviderOptionSelection> {
    let Some(id) = option.as_object().and_then(|option| option.get("id")).and_then(Value::as_str) else {
        return Err(invalid_command(format!("{field}.options[].id is required.")));
    };
    let value = match option.get("value") {
        Some(Value::String(value)) => ProviderOptionSelectionValue::String(value.clone()),
        Some(Value::Bool(value)) => ProviderOptionSelectionValue::Boolean(*value),
        _ => return Err(invalid_command(format!("{field}.options[].value must be a string or a boolean."))),
    };
    Ok(ProviderOptionSelection { id: id.to_owned(), value, origin: rt::Origin::new() })
}

/// `field` names the value in the refusal; default `modelSelection`.
pub fn parse_model_selection(value: Option<&Value>, field: Option<&str>) -> ValidationResult<ModelSelection> {
    let field = field.unwrap_or("modelSelection");
    let Some(value) = value.and_then(Value::as_object) else {
        return Err(invalid_command(format!("{field} must be an object.")));
    };
    let Some(model) = value.get("model").and_then(Value::as_str).filter(|model| !str16::trim(model).is_empty()) else {
        return Err(invalid_command(format!("{field}.model is required.")));
    };
    let options = match value.get("options") {
        None => None,
        Some(Value::Array(options)) => Some(options.iter().map(|option| parse_option(option, field)).collect::<ValidationResult<Vec<_>>>()?),
        Some(_) => return Err(invalid_command(format!("{field}.options must be an array."))),
    };
    Ok(ModelSelection { instance_id: value.get("instanceId").and_then(Value::as_str).map(str::to_owned), model: model.to_owned(), options, origin: rt::Origin::new() })
}

/// One flat string, trimmed, ≤ `MAX_TURN_INPUT_CHARS` (§4.1). With `allow_empty` (TS default false) an absent one is `""`.
///
/// The text is **never rewritten** beyond trimming (§4.6.9): Claude's only user-side command invocation is a text block whose first
/// character is `/`, so no prefix, indent or wrapper may ever be added to a turn.
pub fn parse_turn_input(value: Option<&Value>, allow_empty: bool) -> ValidationResult<String> {
    if value.is_none() && allow_empty {
        return Ok(String::new());
    }
    let Some(value) = value.and_then(Value::as_str) else {
        return Err(invalid_command("input must be a string."));
    };
    let trimmed = str16::trim(value);
    if str16::len(trimmed) > MAX_TURN_INPUT_CHARS {
        return Err(invalid_command(format!("input exceeds {MAX_TURN_INPUT_CHARS} characters.")));
    }
    Ok(trimmed.to_owned())
}

fn parse_attachment(value: &Value, field: &str) -> ValidationResult<AttachmentRef> {
    let refuse = |text: String| Err(invalid_command(format!("{field}{text}")));
    let Some(value) = value.as_object() else { return refuse(" must be an object.".into()) };
    let string = |key: &str| value.get(key).and_then(Value::as_str);
    let Some(id) = string("id").filter(|id| !str16::trim(id).is_empty()) else { return refuse(".id is required.".into()) };
    let Some(name) = string("name").filter(|name| !name.is_empty()) else { return refuse(".name is required.".into()) };
    // The mime is lowercased before it is judged, and the whole set is refused if any member fails (§6.3).
    let mime_type = string("mimeType").map(str::to_lowercase);
    let size = value.get("sizeBytes").and_then(rt::json::num);
    if size.is_some_and(|size| !size.is_finite() || size < 0.0) {
        return refuse(".sizeBytes must be a non-negative number.".into());
    }
    let over = |limit: i64| size.is_some_and(|size| size > limit as f64);
    let size_bytes = size.map(|size| size as i64);

    match string("type") {
        Some("image") => {
            let Some(mime_type) = mime_type.filter(|mime_type| mime_type.starts_with("image/")) else {
                return refuse(".mimeType must be an image type.".into());
            };
            if !SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES.contains(&mime_type.as_str()) {
                return refuse(format!(".mimeType must be one of {}.", SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES.join(", ")));
            }
            let Some(size_bytes) = size_bytes else { return refuse(".sizeBytes is required for an image.".into()) };
            if over(MAX_TURN_IMAGE_BYTES) {
                return refuse(format!(" exceeds the {MAX_TURN_IMAGE_BYTES}-byte image limit."));
            }
            Ok(AttachmentRef::image(id, name, mime_type, size_bytes))
        }
        Some("file") => {
            let Some(size_bytes) = size_bytes else { return refuse(".sizeBytes is required for a file.".into()) };
            if over(MAX_TURN_FILE_BYTES) {
                return refuse(format!(" exceeds the {MAX_TURN_FILE_BYTES}-byte file limit."));
            }
            Ok(AttachmentRef::file(id, name, mime_type, size_bytes))
        }
        // A deliberate forward-compat catch-all so a newer producer cannot break an older decoder (§4.1), still bounded by the file cap.
        _ => {
            if over(MAX_TURN_FILE_BYTES) {
                return refuse(format!(" exceeds the {MAX_TURN_FILE_BYTES}-byte file limit."));
            }
            Ok(AttachmentRef::unknown(id, name, mime_type, size_bytes))
        }
    }
}

/// References only, each rebuilt from its known fields; the whole set is refused if any member fails (§6.3). `field` names the value in
/// the refusal; default `attachments`.
pub fn parse_attachments(value: Option<&Value>, field: Option<&str>) -> ValidationResult<Vec<AttachmentRef>> {
    let field = field.unwrap_or("attachments");
    let list = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(invalid_command(format!("{field} must be an array."))),
    };
    if list.len() > MAX_TURN_ATTACHMENTS {
        return Err(invalid_command(format!("{field} exceeds {MAX_TURN_ATTACHMENTS} entries.")));
    }
    list.iter().enumerate().map(|(index, entry)| parse_attachment(entry, &format!("{field}[{index}]"))).collect()
}

/// `/turn`'s composer chips; `None` when absent.
pub fn parse_composer_context(value: Option<&Value>) -> ValidationResult<Option<Vec<ComposerContextRecord>>> {
    let list = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(list)) => list,
        Some(_) => return Err(invalid_command("context must be an array.")),
    };
    if list.len() > 64 {
        return Err(invalid_command("context exceeds 64 entries."));
    }
    let records = list.iter().enumerate().map(|(index, entry)| {
        let string = |key: &str| entry.as_object()?.get(key)?.as_str().map(str::to_owned);
        let (Some(kind), Some(label)) = (string("kind"), string("label")) else {
            return Err(invalid_command(format!("context[{index}] must carry a kind and a label.")));
        };
        Ok(ComposerContextRecord { kind, label, r#ref: string("ref"), origin: rt::Origin::new() })
    });
    records.collect::<ValidationResult<Vec<_>>>().map(Some)
}

/// The approval or question a command answers.
pub fn parse_request_id(body: &Map<String, Value>) -> ValidationResult<String> {
    let request_id = body.get("requestId").and_then(Value::as_str).filter(|id| !id.is_empty());
    request_id.map(str::to_owned).ok_or_else(|| invalid_command("requestId is required."))
}

/// `/user-input`'s answers, by question id.
pub fn parse_answers(value: Option<&Value>) -> ValidationResult<Map<String, Value>> {
    value.and_then(Value::as_object).cloned().ok_or_else(|| invalid_command("answers must be an object."))
}

/// `/user-input`'s attachments, by question id; `None` when absent.
pub fn parse_attachments_by_question_id(value: Option<&Value>) -> ValidationResult<Option<IndexMap<String, Vec<AttachmentRef>>>> {
    let lists = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(lists)) => lists,
        Some(_) => return Err(invalid_command("attachmentsByQuestionId must be an object.")),
    };
    let parsed = lists.iter().map(|(question_id, list)| {
        let attachments = parse_attachments(Some(list), Some(&format!("attachmentsByQuestionId[{question_id}]")))?;
        Ok((question_id.clone(), attachments))
    });
    parsed.collect::<ValidationResult<IndexMap<_, _>>>().map(Some)
}

/// `targetTurnCount` is a non-negative integer; anything else is 400 (§6.2).
pub fn parse_target_turn_count(value: Option<&Value>) -> ValidationResult<i64> {
    let count = value.and_then(rt::json::int).filter(|count| *count >= 0);
    count.ok_or_else(|| invalid_command("targetTurnCount must be a non-negative integer."))
}

/// `/task/stop`'s `taskId`: the id of a roster row, never empty.
pub fn parse_task_id(value: Option<&Value>) -> ValidationResult<String> {
    let task_id = value.and_then(Value::as_str).map(str16::trim).filter(|id| !id.is_empty());
    task_id.map(str::to_owned).ok_or_else(|| invalid_command("taskId is required."))
}

/// `/interrupt`'s `turnId`; `None` when absent.
pub fn parse_optional_turn_id(value: Option<&Value>) -> ValidationResult<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(turn_id)) if !turn_id.is_empty() => Ok(Some(turn_id.clone())),
        Some(_) => Err(invalid_command("turnId must be a non-empty string.")),
    }
}

/// `/compact`'s optional `idle` precondition (`CompactCommandBody::idle`): `None` when absent, the turn it names otherwise. A malformed
/// one is refused rather than read as a plain compaction: the daemon sends it to compact ONLY an idle chat, never to compact regardless.
pub fn idle_compaction_of(body: &Map<String, Value>) -> ValidationResult<Option<CompactCommandIdle>> {
    let Some(idle) = body.get("idle") else { return Ok(None) };
    let turn_id = idle.as_object().and_then(|idle| idle.get("turnId")).and_then(Value::as_str);
    match turn_id.filter(|id| !id.is_empty() && str16::len(id) <= 200) {
        Some(turn_id) => Ok(Some(CompactCommandIdle { turn_id: turn_id.to_owned() })),
        None => Err(invalid_command("idle.turnId must name a turn.")),
    }
}

/// `/turn`'s `declineApprovals` (a redirect over pending approvals): absent, or a list of request ids, at most a hundred, each a non-empty
/// string. Repeats are dropped, keeping the first place.
pub fn parse_decline_approvals(value: Option<&Value>) -> ValidationResult<Option<Vec<String>>> {
    if matches!(value, None | Some(Value::Null)) {
        return Ok(None);
    }
    let ids = value.and_then(Value::as_array).filter(|list| list.len() <= 100).and_then(|list| {
        let ids = list.iter().map(|entry| entry.as_str().filter(|id| !id.is_empty()).map(str::to_owned));
        ids.collect::<Option<IndexSet<String>>>()
    });
    match ids {
        Some(ids) => Ok(Some(ids.into_iter().collect())),
        None => Err(invalid_command("declineApprovals must be a list of request ids.")),
    }
}
