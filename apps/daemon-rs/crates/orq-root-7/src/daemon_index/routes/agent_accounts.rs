//! Managed agent accounts and their sign-in links (`/api/agent-accounts`).
use super::{answer, body, no_method, on, text, words};
use crate::daemon_index::server::{ServerContext, ServerMode};
use crate::daemon_index::services::{AgentAccountHomes, ClaudeSignIn, Services, present};
use fastify::{Payload, Reply, Request};
use orq_api_5::api_pkg::SetAgentAccountDefaultsRequest;
use orq_api_agent_chat_13::api_pkg::agent_chat::AccountCommandBody;
use orq_root_4::agent_account_paths::AgentAccountError;
use orq_root_4::agent_accounts::ImportAccountInput;
use orq_root_4::claude_oauth_link::ClaudeLinkErrorCode;
use orq_root_4::device_link::{DeviceLinkErrorCode, DeviceLinkService};
use orq_root_5::agent_account_removal::{ACCOUNT_IN_UNCLAIMED_PANE_ERROR, AccountReleaseDeps, account_still_in_use_error, release_account_for_removal};
use rt::json::Value;
use rt::path::join;
use rt::{Error, Result, crypto, env, json, str16};
use serde::Serialize;
use serde_json::json;
use std::rc::Rc;

/// The managed homes (Claude/Codex/Grok credentials): import, list, remove, defaults, and their sign-in links.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    app.get("/api/agent-accounts", on(ctx, |ctx, _, _| async move {
        let accounts = accounts(&ctx, "refreshLoginStatuses")?;
        accounts.refresh_login_statuses().await;
        answer(&accounts.list()?)
    }));
    app.post("/api/agent-accounts", on(ctx, import));
    app.delete("/api/agent-accounts/:id", on(ctx, remove));
    register_device_link(ctx, "grok", |services| present(&services.grok_device_link, "status"));
    register_device_link(ctx, "codex", |services| present(&services.codex_device_link, "status"));
    // The Claude account's sign-in link. Start answers the Claude.ai authorize URL; the code its callback page shows comes back on `/code`,
    // and the daemon exchanges it for a managed account. State moves on `claude-link.changed`.
    app.get("/api/agent-accounts/claude/link", on(ctx, |ctx, _, _| async move { answer(&claude_link(&ctx)?.status()?) }));
    app.post("/api/agent-accounts/claude/link", on(ctx, |ctx, _, reply| async move {
        match claude_link(&ctx)?.start()? {
            Ok(link) => answer(&link),
            Err(refusal) => refuse(&reply, 409, &refusal.error),
        }
    }));
    app.post("/api/agent-accounts/claude/link/code", on(ctx, submit_claude_code));
    app.delete("/api/agent-accounts/claude/link", on(ctx, |ctx, _, _| async move { answer(&claude_link(&ctx)?.cancel()?) }));
    app.put("/api/agent-accounts/defaults", on(ctx, set_defaults));
}

fn accounts(ctx: &ServerContext, method: &str) -> Result<Rc<dyn AgentAccountHomes>> {
    present(&ctx.services.agent_accounts, method)
}

fn claude_link(ctx: &ServerContext) -> Result<Rc<dyn ClaudeSignIn>> {
    present(&ctx.services.claude_oauth_link, "status")
}

/// `reply.code(status).send({ error })`: these routes answer no code.
fn refuse(reply: &Reply, status: i64, error: &str) -> Result<Payload> {
    reply.code(status).send(json!({ "error": error }))
}

/// The result, or 400 with an `AgentAccountError`'s message; any other error is thrown.
fn settle<T: Serialize>(reply: &Reply, result: Result<T>) -> Result<Payload> {
    match result {
        Ok(value) => answer(&value),
        Err(error) if error.is::<AgentAccountError>() => refuse(reply, 400, error.message()),
        Err(error) => Err(error),
    }
}

async fn import(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let grok_login = text(&body, "fromSystem") == Some("grok");
    let from = match ctx.options.mode {
        ServerMode::Remote => words(&body, "from", "body.from?.trim")?,
        // The host's own login has a path of its own.
        ServerMode::Local if grok_login => None,
        ServerMode::Local => words(&body, "from", "input.from?.trim")?,
    };
    let from = from.map(str::to_owned);
    // Reading an arbitrary host path bypasses the file API's sandbox, so it is allowed only over the local unix socket; remote clients must
    // upload `content`.
    if ctx.options.mode == ServerMode::Remote && from.as_deref().is_some_and(|from| !str16::trim(from).is_empty()) {
        return refuse(
            &reply,
            403,
            "Importing from a host path is only allowed locally over the unix socket; upload the file content instead.",
        );
    }
    // `fromSystem: "grok"` adopts the host's own terminal `grok login`: a FIXED server-side path (no traversal surface), so it stays allowed
    // on the remote transport.
    if grok_login {
        let home = env::get("GROK_HOME").filter(|home| !home.is_empty()).unwrap_or_else(|| join(&[&ctx.resolved.vars.userhome, ".grok"]));
        let from = Some(join(&[&home, "auth.json"]));
        let imported = accounts(&ctx, "importAccount")?.import_account(ImportAccountInput { from, label: text(&body, "label").map(str::to_owned), content: None }).await;
        if imported.as_ref().is_err_and(|error| error.code() == Some("ENOENT")) {
            return refuse(&reply, 400, "No grok login found on the server — run `grok login` in a terminal first.");
        }
        return settle(&reply, imported);
    }
    // `content` is read only once there is no host path beside it.
    let content = match body.get("content") {
        None => None,
        Some(Value::String(content)) => Some(content.clone()),
        Some(_) if from.as_deref().is_some_and(|from| !str16::trim(from).is_empty()) => Some(String::new()),
        content => return Err(no_method("input.content.trim", content)),
    };
    // The label is read only once there is a credential file to name.
    let given = |text: &Option<String>| text.as_deref().is_some_and(|text| !str16::trim(text).is_empty());
    let label = if given(&content) || given(&from) { words(&body, "label", "input.label?.trim")?.map(str::to_owned) } else { None };
    let input = ImportAccountInput { content, from, label };
    settle(&reply, accounts(&ctx, "importAccount")?.import_account(input).await)
}

async fn remove(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    let sessions = present(&ctx.services.sessions, "list")?;
    let accounts = accounts(&ctx, "list")?;
    // Before any chat moves: a pane without a tab record cannot be asked to move, only waited for.
    sessions.release_ended_panes().await;
    if sessions.unclaimed_account_ids().contains(id) {
        return refuse(&reply, 409, ACCOUNT_IN_UNCLAIMED_PANE_ERROR);
    }
    // Idle chats on the account move to another one first; a working session or an open terminal tab refuses
    // the removal.
    if let Some(agent_chat) = ctx.services.agent_chat.clone() {
        let deps = AccountReleaseDeps {
            sessions: sessions.list(None),
            accounts: accounts.list()?,
            switch_account: Rc::new(move |session_id, input| {
                let agent_chat = agent_chat.clone();
                Box::pin(async move {
                    let input = AccountCommandBody { command_id: input.command_id, account_id: input.account_id, while_busy: false };
                    agent_chat.switch_account(&session_id, input).await.map(drop)
                })
            }),
            new_command_id: Rc::new(crypto::random_uuid),
        };
        if let Err(error) = release_account_for_removal(id, &deps).await {
            return refuse(&reply, 409, &error);
        }
    }
    // A session still running under the account would write its next line into the deleted home and re-create it as an orphan, so it goes
    // first.
    if sessions.live_account_ids().contains(id) {
        let listed = sessions.list(None);
        let using = listed.iter().filter(|session| session.account_id.as_deref() == Some(id));
        return refuse(&reply, 409, &account_still_in_use_error(using));
    }
    settle(&reply, accounts.remove_account(id).await.map(|()| json!({ "ok": true })))
}

/// One agent's device-code link. Start answers the prompt to show the user and polls the provider in the background; the state moves on the
/// agent-accounts channel (`<agent>-link.changed`), and a granted link becomes a managed account (`agent-accounts.changed`).
fn register_device_link<H: 'static, T: 'static>(
    ctx: &Rc<ServerContext>,
    agent: &str,
    link: fn(&Services) -> Result<Rc<DeviceLinkService<H, T>>>,
) {
    let app = &ctx.app;
    let path = format!("/api/agent-accounts/{agent}/link");
    app.get(&path, on(ctx, move |ctx, _, _| async move { answer(&link(&ctx.services)?.status()) }));
    app.post(&path, on(ctx, move |ctx, _, reply| async move {
        match link(&ctx.services)?.start().await? {
            Ok(link) => answer(&link),
            Err(refusal) => refuse(&reply, if refusal.code == DeviceLinkErrorCode::Conflict { 409 } else { 502 }, &refusal.error),
        }
    }));
    app.delete(&path, on(ctx, move |ctx, _, _| async move { answer(&link(&ctx.services)?.cancel()) }));
}

async fn submit_claude_code(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let Some(code) = text(&body, "code").filter(|code| !str16::trim(code).is_empty()) else {
        return refuse(&reply, 400, "Paste the code from the Claude sign-in page.");
    };
    match claude_link(&ctx)?.submit(code).await? {
        Ok(account) => answer(&account),
        Err(refusal) => {
            let status = match refusal.code {
                ClaudeLinkErrorCode::Idle | ClaudeLinkErrorCode::Conflict => 409,
                ClaudeLinkErrorCode::Invalid => 400,
                ClaudeLinkErrorCode::Upstream => 502,
            };
            refuse(&reply, status, &refusal.error)
        }
    }
}

async fn set_defaults(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    if !body.is_object() && !body.is_array() {
        return Err(Error::type_error(format!("Cannot use 'in' operator to search for 'claude' in {}", json::string(&body))));
    }
    // A null clears the default; an absent agent keeps it. Anything that is no string names no account.
    let patched = |agent: &str| body.get(agent).map(|id| if id.is_null() { None } else { Some(json::string(id)) });
    let patch = SetAgentAccountDefaultsRequest { claude: patched("claude"), codex: patched("codex"), grok: patched("grok") };
    settle(&reply, accounts(&ctx, "setDefaults")?.set_defaults(patch).await)
}
