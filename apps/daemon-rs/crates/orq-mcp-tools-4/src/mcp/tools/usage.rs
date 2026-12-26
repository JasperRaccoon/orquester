//! Port of apps/daemon/src/mcp/tools/usage.ts
//!
//! Catalog family module `usage` (get_usage) (unified MCP design 2026-10-15 §4 row 18, §4.1, ruling S9): quota
//! windows, cost by day or ISO week, and one chat session's tokens and cost.
use super::{object_of, set, spread, tolerate_rows, tool_error, with_query};
use futures::future::join_all;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAccount, AgentUsage, ChatThreadUsageRow, ToolsetId, UsageResponse, UsageTokenRow, UsageTokensResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::agent_chat_routes;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::expect_ok;
use orq_mcp_2::mcp::addressing::canonical_project;
use orq_mcp_3::mcp::agents::provider_rows;
use orq_mcp_3::mcp::usage_view::{CostBucket, CostChats, CostViewOptions, SessionUsageViewOptions, UsageViewOptions, cost_view, session_usage_view, usage_view};
use orq_mcp_4::mcp::reads::{read_thread, require_chat_session};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolResultKind, ToolSpec, define_tool,
};
use rt::Result;
use rt::json::{self, Map, Value};
use serde::Deserialize;
use std::rc::Rc;
use zod::z;

rt::string_enum! {
    /// get_usage's `include`.
    enum Include { Quota = "quota", Cost = "cost", Session = "session" }
}

/// The agents whose cost comes from Orquester's own chat logs (`/api/usage/chat-threads`).
const CHAT_AGENTS: &[&str] = &["grok", "opencode"];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageArgs {
    include: Option<Vec<Include>>,
    bucket: CostBucket,
    #[serde(with = "rt::serde_ext::int")]
    days: i64,
    session_id: Option<String>,
    refresh: bool,
}

impl UsageArgs {
    /// `include` as given, else `session` when a sessionId is named, else `quota` (§4.1).
    fn wants(&self, include: Include) -> bool {
        match &self.include {
            Some(wanted) => wanted.contains(&include),
            None => include == if self.session_id.is_some() { Include::Session } else { Include::Quota },
        }
    }
}

/// `sessionId` only with `session`, and `session` only with a `sessionId`: an argument that would be ignored is refused.
fn assert_args(args: &UsageArgs) -> Result<()> {
    if args.wants(Include::Session) && args.session_id.is_none() {
        return Err(tool_error("INVALID_ARGUMENT", "include \"session\" needs sessionId (list_sessions)."));
    }
    if !args.wants(Include::Session) && args.session_id.is_some() {
        return Err(tool_error("INVALID_ARGUMENT", "sessionId applies to include \"session\" only: add it to include."));
    }
    Ok(())
}

/// The model id each of an adapter's slugs runs, from the provider catalogue (a Claude slug like `opus` or `default` names its resolved
/// `claude-…` id as `sub_provider`), so the price table can price it. Empty when the catalogue says nothing (or cannot be read): a
/// slug it lacks is priced as itself.
async fn resolved_models(api: &dyn DaemonApi, adapter: &str) -> Result<IndexMap<String, String>> {
    let res = api.request(DaemonMethod::Get, agent_chat_routes::PROVIDERS, DaemonRequestOptions::default()).await?;
    let row = if res.status < 400 { provider_rows(&res.body).swap_remove(adapter) } else { None };
    let models = row.map(|row| row.models).unwrap_or_default();
    Ok(models.into_iter().filter_map(|model| Some((model.slug, model.sub_provider.filter(|id| !id.is_empty())?))).collect())
}

/// An agent's cost in Orquester's own chats; no usage when it could not be read.
async fn chat_cost(api: &dyn DaemonApi, agent: &str) -> CostChats {
    let usage = match api.request(DaemonMethod::Get, "/api/usage/chat-threads", with_query([("agent", agent)])).await {
        Ok(mut res) if res.status < 400 => {
            tolerate_rows::<ChatThreadUsageRow>(res.body.get_mut("rows"));
            json::from_value(res.body).ok()
        }
        _ => None,
    };
    CostChats { agent: agent.to_owned(), usage }
}

async fn run_usage(args: UsageArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    assert_args(&args)?;
    let api = &*ctx.api;
    let mut result = Map::new();
    if args.wants(Include::Quota) {
        let opts = if args.refresh { with_query([("refresh", "1")]) } else { DaemonRequestOptions::default() };
        let mut usage = api.request(DaemonMethod::Get, "/api/usage", opts).await?;
        tolerate_rows::<AgentUsage>(usage.body.get_mut("agents"));
        let usage: UsageResponse = expect_ok(usage)?;
        let mut res = api.request(DaemonMethod::Get, "/api/agent-accounts", DaemonRequestOptions::default()).await?;
        tolerate_rows::<AgentAccount>(res.body.get_mut("accounts"));
        let accounts: Vec<AgentAccount> = match res.body.get_mut("accounts").map(Value::take) {
            Some(accounts) if res.status < 400 && !accounts.is_null() => json::from_value(accounts)?,
            _ => vec![],
        };
        // Chat callers never see an account's email (§4.1).
        let view = usage_view(&usage, &accounts, ctx.now(), UsageViewOptions { with_email: Some(ctx.caller.is_external()) });
        spread(&mut result, object_of(&view));
    }
    if args.wants(Include::Cost) {
        let mut tokens = api.request(DaemonMethod::Get, "/api/usage/tokens", DaemonRequestOptions::default()).await?;
        tolerate_rows::<UsageTokenRow>(tokens.body.get_mut("rows"));
        let tokens: UsageTokensResponse = expect_ok(tokens)?;
        // Grok and OpenCode have no transcript the Cost tab scans: their reported cost from Orquester's own chats (labelled so).
        let chats = join_all(CHAT_AGENTS.iter().map(|agent| chat_cost(api, agent))).await;
        set(&mut result, "cost", cost_view(&tokens, CostViewOptions { days: args.days, bucket: args.bucket, now: ctx.now() }, &chats));
    }
    if let Some(session_id) = args.session_id.as_deref().filter(|_| args.wants(Include::Session)) {
        require_chat_session(api, session_id).await?;
        let snapshot = read_thread(api, session_id).await?;
        let models = resolved_models(api, snapshot.head.adapter.as_str()).await?;
        let resolve_model = |slug: &str| models.get(slug).map_or(slug, String::as_str).to_owned();
        set(&mut result, "session", session_usage_view(&snapshot, SessionUsageViewOptions { resolve_model: Some(&resolve_model) }));
    }
    Ok(result)
}

fn get_usage() -> AnyOrquesterTool {
    let includes = z::enum_(Include::ALL.iter().map(|include| include.as_str()));
    let spec = ToolSpec {
        name: "get_usage".into(),
        title: "Get usage and cost".into(),
        description: "quota: % USED per account window, with resets. cost: API-equivalent USD per agent/model by UTC day or ISO week (Grok, OpenCode: their reported cost in Orquester chats only). session: one chat's tokens and cost (see costSource; partial: older turns uncounted). Never poll.".into(),
        input: z::shape([
            ("include", z::array(includes).min(1).max(3).optional().describe("Default quota (session with sessionId).")),
            ("bucket", z::enum_(CostBucket::ALL.iter().map(|bucket| bucket.as_str())).default("day")),
            ("days", z::number().int().min(1).max(90).default(7)),
            ("sessionId", z::string().min(1).max(200).optional()),
            ("refresh", z::boolean().default(false)),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: UsageArgs, ctx: ScopeContext| {
        assert_args(&args)?;
        let claim = ScopeClaim { reads: ScopeReads::Metadata, ..Default::default() };
        let session_id = match args.session_id {
            Some(ref session_id) if args.wants(Include::Session) => session_id.clone(),
            _ => return Ok(claim),
        };
        // One session's usage is that session's metadata: its project is the target the gate classifies (§5.2).
        let session = require_chat_session(&*ctx.api, &session_id).await?;
        let project = if session.project_path.is_empty() { None } else { canonical_project(&*ctx.api, &session.project_path).await };
        Ok(ScopeClaim { projects: project.map(|project| project.canonical).into_iter().collect(), sessions: vec![session_id], ..claim })
    };
    define_tool(OrquesterTool::new(spec, scope, run_usage))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([get_usage()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn usage_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "usage_test.rs"]
mod usage_test;
