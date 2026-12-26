//! Port of apps/daemon/src/mcp/tools/notify.ts
//!
//! Catalog family module `notify` (notify_user) (unified MCP design 2026-10-15 §4 row 19, §4.1, §5.6).
use super::{object, tool_error, with_body};
use orq_api_5::api_pkg::{PUSH_NOTIFY_BODY_MAX_CHARS, PUSH_NOTIFY_TITLE_MAX_CHARS, PushNotifyResponse, ToolsetId, sanitize_approval_label};
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_1::mcp::errors::expect_ok;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, MUTATING, OrquesterTool, ScopeClaim, ScopeContext, Tier, ToolResultKind, ToolSpec, define_tool,
};
use rt::json::{self, Map, Value};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::z;

#[derive(Deserialize)]
struct NotifyArgs {
    title: String,
    body: Option<String>,
}

async fn run_notify(args: NotifyArgs, ctx: CallContext) -> rt::Result<Map<String, Value>> {
    // The push shows the title flattened to safe text: one with nothing left to show is refused before any slot is taken.
    if sanitize_approval_label(&args.title, Some(PUSH_NOTIFY_TITLE_MAX_CHARS)).is_empty() {
        return Err(tool_error("INVALID_ARGUMENT", "title has no visible text."));
    }
    let mut body = json!({ "title": args.title });
    if let Some(text) = json::non_empty(args.body.as_deref()) {
        body["body"] = text.into();
    }
    // A chat's push deep-links to that chat; the route forces it from the principal anyway.
    if let Some(caller) = ctx.caller.thread() {
        body["sessionId"] = caller.thread_id.as_str().into();
    }
    let res: PushNotifyResponse = expect_ok(ctx.api.request(DaemonMethod::Post, "/api/push/notify", with_body(body)).await?)?;
    Ok(object(json!({ "sent": res.sent })))
}

fn notify_user() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "notify_user".into(),
        title: "Notify the user".into(),
        description: "A Web Push to the user's devices, for what they must see while away (done, blocked); never progress. `sent`: devices reached.".into(),
        input: z::shape([
            ("title", z::string().trim().min(1).max(PUSH_NOTIFY_TITLE_MAX_CHARS)),
            ("body", z::string().trim().min(1).max(PUSH_NOTIFY_BODY_MAX_CHARS).optional()),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::ChatExtras,
        tier: Tier::Act.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: NotifyArgs, _ctx: ScopeContext| Ok(ScopeClaim::default());
    define_tool(
        OrquesterTool::new(spec, scope, run_notify)
            .with_chat_note("Opens this chat; one per 5 min.")
            .with_external_note("One per minute.")
            // A push changes no Orquester state and works while planning; the daemon keys its rate limit on the caller.
            .with_plan_safe(),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([notify_user()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn notify_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
