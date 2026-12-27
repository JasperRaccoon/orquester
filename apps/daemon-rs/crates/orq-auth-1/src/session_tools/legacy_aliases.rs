//! Port of apps/daemon/src/session-tools/legacy-aliases.ts
//!
//! Legacy chat-tool aliases (unified MCP design 2026-10-15 §14.1, D-9): an agent host that booted before the unified catalog still advertises the 16
//! old session-tool names, and its chats call them until its drain-restart. Once the catalog no longer serves such a name, the daemon maps the call
//! onto the tool that replaced it, with the OLD semantics:
//!
//! - `thread_send` without `wait` → `send_message {reply: "none"}` (a working target is steered, as before); with `wait` → `send_message {reply:
//!   "wait"}` and `ctx.legacy_alias`, which tells `send_message` to skip the queue rule's notify conversion (a timeout just returns);
//! - `thread_create` → `create_session {reply: "none"}`; `delegate_task` → `create_session {delegate: true, reply: "none"}` (the old tool never
//!   delivered results);
//! - `task_status` → `get_session`; `thread_wait` / `task_wait` → `wait_for_session`; `thread_interrupt` / `task_cancel` → `control_session {action:
//!   "interrupt"}`;
//! - `thread_list` → `list_sessions`, `thread_read` → `read_transcript`, `thread_fork` → `fork_session`, `thread_merge_back` → `merge_back_session`,
//!   `agent_catalog` → `list_agents` (its chat view).
//!
//! A name the catalog still serves is never aliased (the catalog's own tool answers it), and an alias whose target the catalog does not serve yet is
//! no alias: the name is then unknown. The aliases' input shapes are a frozen copy of the old tools' FIELD NAMES: the target's own schema validates
//! the mapped arguments, so its refusal text is the one every caller meets.
//!
//! Daemon-only: the route (`route.rs`) resolves names through [`chat_tool_by_name`].
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::argument_problems;
use orq_mcp_7::mcp::executor::audience_schema;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ApprovalFn, Audience, CallContext, OrquesterTool, PerCall, ToolArgs};
use orq_mcp_catalog_2::mcp::catalog::tool_by_name;
use rt::Result;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use zod::{Schema, ZodRawShape, z};

/// One legacy name: the tool that replaced it, its old input fields, and the mapping.
struct LegacyChatToolAlias {
    /// The catalog tool that replaced it.
    target: &'static str,
    /// The old tool's input fields (loose: the target's schema validates the mapped call).
    input: ZodRawShape,
    map: fn(&ToolArgs) -> ToolArgs,
    /// Set `ctx.legacy_alias` on the target's call (old semantics no argument can carry).
    legacy_semantics: Option<fn(&ToolArgs) -> bool>,
}

/// The `args` that are there among `keys` (an omitted field stays omitted for the target).
fn pick(args: &ToolArgs, keys: &[&str]) -> ToolArgs {
    keys.iter().filter_map(|&key| Some((key.to_owned(), args.get(key)?.clone()))).collect()
}

/// `args[from]` as `to`, when it is there.
fn renamed(args: &ToolArgs, from: &str, to: &str) -> ToolArgs {
    args.get(from).map(|value| (to.to_owned(), value.clone())).into_iter().collect()
}

/// `args` with `more` after them.
fn with(mut args: ToolArgs, more: impl IntoIterator<Item = (String, Value)>) -> ToolArgs {
    args.extend(more);
    args
}

fn field(key: &str, value: impl Into<Value>) -> (String, Value) {
    (key.to_owned(), value.into())
}

const SETTINGS_KEYS: &[&str] = &["agent", "model", "options", "accountId", "runtimeMode", "title"];

fn settings() -> [(&'static str, Schema); 6] {
    [
        ("agent", z::string().optional()),
        ("model", z::string().optional()),
        ("options", z::record_of(z::union([z::string(), z::boolean()])).optional()),
        ("accountId", z::string().optional()),
        ("runtimeMode", z::string().optional()),
        ("title", z::string().optional()),
    ]
}

/// The fields both creating aliases send on.
fn creation(args: &ToolArgs) -> ToolArgs {
    with(pick(args, &["prompt"]), pick(args, SETTINGS_KEYS))
}

fn waits(args: &ToolArgs) -> bool {
    args.get("wait") == Some(&Value::Bool(true))
}

/// Spec §14.1's table.
fn legacy_chat_tool_alias(name: &str) -> Option<LegacyChatToolAlias> {
    let alias = |target, input, map| LegacyChatToolAlias { target, input, map, legacy_semantics: None };
    let id = z::string;
    let text = z::string;
    let seconds = || z::number().optional();
    Some(match name {
        "thread_list" => alias("list_sessions", z::shape([("limit", z::number().optional())]), |args| pick(args, &["limit"])),
        "thread_read" => alias(
            "read_transcript",
            z::shape([
                ("threadId", id()),
                ("turns", z::number().optional()),
                ("beforeTurn", z::number().optional()),
                ("include", z::array(z::string()).optional()),
                ("maxChars", z::number().optional()),
            ]),
            |args| with(renamed(args, "threadId", "sessionId"), pick(args, &["turns", "beforeTurn", "include", "maxChars"])),
        ),
        "thread_create" => alias("create_session", z::shape([("prompt", text())].into_iter().chain(settings())), |args| {
            with(creation(args), [field("reply", "none")])
        }),
        "delegate_task" => alias("create_session", z::shape([("prompt", text())].into_iter().chain(settings())), |args| {
            with(creation(args), [field("delegate", true), field("reply", "none")])
        }),
        "agent_catalog" => alias(
            "list_agents",
            z::shape([("agent", z::string().optional()), ("model", z::string().optional())]),
            |args| pick(args, &["agent", "model"]),
        ),
        "thread_send" => LegacyChatToolAlias {
            legacy_semantics: Some(waits),
            ..alias(
                "send_message",
                z::shape([("threadId", id()), ("text", text()), ("wait", z::boolean().optional()), ("timeoutSeconds", seconds())]),
                |args| {
                    let sent = with(renamed(args, "threadId", "sessionId"), pick(args, &["text"]));
                    if waits(args) {
                        with(with(sent, [field("reply", "wait")]), pick(args, &["timeoutSeconds"]))
                    } else {
                        with(sent, [field("reply", "none")])
                    }
                },
            )
        },
        "thread_wait" => alias("wait_for_session", z::shape([("threadId", id()), ("timeoutSeconds", seconds())]), |args| {
            with(renamed(args, "threadId", "sessionId"), pick(args, &["timeoutSeconds"]))
        }),
        "thread_interrupt" => alias("control_session", z::shape([("threadId", id())]), |args| {
            with(renamed(args, "threadId", "sessionId"), [field("action", "interrupt")])
        }),
        "thread_fork" => alias(
            "fork_session",
            z::shape([("throughTurn", z::number().optional()), ("messageId", z::string().optional()), ("title", z::string().optional())]),
            |args| pick(args, &["throughTurn", "messageId", "title"]),
        ),
        "thread_merge_back" => alias("merge_back_session", z::shape([("text", text())]), |args| pick(args, &["text"])),
        "task_status" => alias("get_session", z::shape([("taskId", id())]), |args| renamed(args, "taskId", "sessionId")),
        "task_wait" => alias("wait_for_session", z::shape([("taskId", id()), ("timeoutSeconds", seconds())]), |args| {
            with(renamed(args, "taskId", "sessionId"), pick(args, &["timeoutSeconds"]))
        }),
        "task_cancel" => alias("control_session", z::shape([("taskId", id())]), |args| {
            with(renamed(args, "taskId", "sessionId"), [field("action", "interrupt")])
        }),
        _ => return None,
    })
}

/// The target's arguments of a legacy call, checked by the target's own schema.
struct Mapping {
    name: String,
    map: fn(&ToolArgs) -> ToolArgs,
    schema: Schema,
}
impl Mapping {
    fn mapped(&self, args: &ToolArgs) -> Result<ToolArgs> {
        match self.schema.safe_parse(&Value::Object((self.map)(args))) {
            Ok(Value::Object(mapped)) => Ok(mapped),
            // An object schema answers an object.
            Ok(_) => Ok(ToolArgs::new()),
            Err(error) => Err(ToolError::new("INVALID_ARGUMENT", argument_problems(&self.name, &error)).into()),
        }
    }

    /// A per-call property of the target, decided on the mapped arguments.
    fn per_call<T: Clone + 'static>(self: &Rc<Self>, value: &PerCall<ToolArgs, T>) -> PerCall<ToolArgs, T> {
        match value {
            PerCall::Fixed(value) => PerCall::Fixed(value.clone()),
            PerCall::ByCall(decide) => {
                let (this, decide) = (self.clone(), decide.clone());
                PerCall::ByCall(Rc::new(move |args, scope| decide(&this.mapped(args)?, scope)))
            }
        }
    }
}

/// The legacy name as a catalog tool running `target` with the mapped arguments: tier, families, scope, preview and run are the target's, so the
/// gate, cards and turn policy judge the call exactly as they judge the target.
fn alias_tool(name: &str, alias: LegacyChatToolAlias, target: AnyOrquesterTool) -> AnyOrquesterTool {
    let LegacyChatToolAlias { target: _, input, map, legacy_semantics } = alias;
    let mapping = Rc::new(Mapping { name: name.to_owned(), map, schema: audience_schema(&target, Audience::Chat) });
    Rc::new(OrquesterTool {
        name: name.to_owned(),
        title: target.title.clone(),
        description: target.description.clone(),
        chat_note: None,
        external_note: None,
        input,
        chat_only_input: vec![],
        external_only_input: vec![],
        audiences: vec![Audience::Chat],
        toolset: target.toolset,
        tier: mapping.per_call(&target.tier),
        admin_family: target.admin_family.as_ref().map(|family| mapping.per_call(family)),
        plan_safe: target.plan_safe,
        spend_family: mapping.per_call(&target.spend_family),
        scope: {
            let (mapping, target) = (mapping.clone(), target.clone());
            Rc::new(move |args, ctx| match mapping.mapped(&args) {
                Ok(args) => target.scope(args, ctx),
                Err(error) => Box::pin(async move { Err(error) }),
            })
        },
        approval: target.approval.clone().map(|approval| -> ApprovalFn<ToolArgs> {
            let mapping = mapping.clone();
            Rc::new(move |args, ctx| match mapping.mapped(&args) {
                Ok(args) => approval(args, ctx),
                Err(error) => Box::pin(async move { Err(error) }),
            })
        }),
        annotations: target.annotations,
        result_kind: target.result_kind,
        secret_result_keys: target.secret_result_keys.clone(),
        always_load: false,
        run: Rc::new(move |args, ctx| match mapping.mapped(&args) {
            Ok(mapped) => {
                let legacy = legacy_semantics.is_some_and(|legacy| legacy(&args));
                target.run(mapped, if legacy { CallContext { legacy_alias: Some(mapping.name.clone()), ..ctx } } else { ctx })
            }
            Err(error) => Box::pin(async move { Err(error) }),
        }),
    })
}

thread_local! {
    static ALIAS_CACHE: RefCell<HashMap<String, AnyOrquesterTool>> = RefCell::default();
}

/// A chat tool by name: the catalog's own, else the alias of a legacy name whose target the catalog serves (old semantics), else `None`. `lookup`
/// replaces the catalog (tests); only the catalog's aliases are cached.
pub fn chat_tool_by_name(name: &str, lookup: Option<&dyn Fn(&str) -> Option<AnyOrquesterTool>>) -> Option<AnyOrquesterTool> {
    let find = |name: &str| lookup.map_or_else(|| tool_by_name(name, Some(Audience::Chat)), |lookup| lookup(name));
    if let Some(own) = find(name) {
        return Some(own);
    }
    let alias = legacy_chat_tool_alias(name)?;
    let target = find(alias.target)?;
    // The production catalog is static: cache per name (a test passing its own lookup is not cached).
    if lookup.is_some() {
        return Some(alias_tool(name, alias, target));
    }
    ALIAS_CACHE.with_borrow_mut(|cache| Some(cache.entry(name.to_owned()).or_insert_with(|| alias_tool(name, alias, target)).clone()))
}

#[cfg(test)]
#[path = "legacy_aliases_test.rs"]
mod legacy_aliases_test;
