//! Port of apps/daemon/src/mcp/tools/tailnet.ts
//!
//! Catalog family `tailnet` (tailnet machines spec 2026-11-22 §4.7.4): `share_preview` and `unshare_preview`, chat-only, advertised
//! while Tailscale on the daemon host can serve HTTPS (`session_tools/manifest.rs`). Act tier, no card: a share reaches only
//! tailnet members, and the daemon ends it when the chat closes or the port stops listening.
//!
//! Both go through `DaemonApi::request` to `tailnet_routes::previews`, whose handler reads the chat and its project from the stamped
//! agent principal (a box project's port is shared through its host forward) and never takes a port another app serves.
use super::{chat_caller, object, own_chat_claim, with_body};
use orq_api_5::api_pkg::{TailnetPreviewShareResponse, TailnetPreviewSharesResponse, ToolsetId, tailnet_routes};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, MUTATING, MUTATING_IDEMPOTENT, OrquesterTool, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolAnnotations,
    ToolResultKind, ToolSpec, define_tool,
};
use rt::json::{self, Map, Value};
use serde::Deserialize;
use serde_json::json;
use std::rc::Rc;
use zod::{Schema, z};

fn port() -> Schema {
    z::number().int().min(1024).max(65535).describe("The port the dev server listens on, as this chat sees it (in its box, for a box project).")
}

#[derive(Deserialize)]
struct PortArgs {
    #[serde(with = "rt::serde_ext::int")]
    port: i64,
}

/// The daemon's refusal, with the problem's fix appended so the agent can tell the user what to do.
fn refusal(res: &DaemonResponse) -> rt::Error {
    let error = daemon_error(res, None);
    match json::get_str(&res.body, &["problem", "fix"]) {
        Some(fix) => ToolError { message: format!("{} Fix: {fix}", error.message), ..error }.into(),
        None => error.into(),
    }
}

fn own_chat(ctx: &ScopeContext, name: &str) -> rt::Result<ScopeClaim> {
    chat_caller(&ctx.caller, name)?;
    Ok(own_chat_claim(ctx, ScopeReads::None, true))
}

async fn run_share(args: PortArgs, ctx: CallContext) -> rt::Result<Map<String, Value>> {
    let res = ctx.api.request(DaemonMethod::Post, tailnet_routes::PREVIEWS, with_body(json!({ "port": args.port }))).await?;
    if res.status >= 400 {
        return Err(refusal(&res));
    }
    let TailnetPreviewShareResponse { preview } = json::from_value(res.body)?;
    let mut result = object(json!({ "url": preview.url, "port": args.port }));
    if preview.port != args.port {
        result.insert("hostPort".into(), preview.port.into());
    }
    Ok(result)
}

fn share_preview() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "share_preview".into(),
        title: "Share a dev server on the tailnet".into(),
        description: "Share a running dev server (Vite, Next, …) at https://<this server>.ts.net:<port> so the user can open it on their other devices on the tailnet (phone, laptop). The dev server must already listen on the port. Only tailnet members can reach it; it stops when this chat closes or the port stops listening.".into(),
        input: z::shape([("port", port())]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Tailnet,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations { open_world_hint: Some(true), ..MUTATING_IDEMPOTENT },
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: PortArgs, ctx: ScopeContext| own_chat(&ctx, "share_preview");
    let note = "If the page answers \"host not allowed\" (Vite), add '.ts.net' to server.allowedHosts and restart the dev server.";
    define_tool(OrquesterTool::new(spec, scope, run_share).with_chat_note(note))
}

async fn run_unshare(args: PortArgs, ctx: CallContext) -> rt::Result<Map<String, Value>> {
    let res = ctx.api.request(DaemonMethod::Delete, &tailnet_routes::preview(args.port), DaemonRequestOptions::default()).await?;
    if res.status >= 400 {
        return Err(refusal(&res));
    }
    let TailnetPreviewSharesResponse { previews } = json::from_value(res.body)?;
    let shared: Vec<Value> = previews.iter().map(|preview| json!({ "port": preview.port, "url": preview.url })).collect();
    Ok(object(json!({ "shared": shared })))
}

fn unshare_preview() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "unshare_preview".into(),
        title: "Stop sharing a dev server".into(),
        description: "Stop sharing a port this chat shared with share_preview. Answers the ports this chat still shares.".into(),
        input: z::shape([("port", port())]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Tailnet,
        tier: Tier::Act.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |_args: PortArgs, ctx: ScopeContext| own_chat(&ctx, "unshare_preview");
    define_tool(OrquesterTool::new(spec, scope, run_unshare))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([share_preview(), unshare_preview()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn tailnet_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
