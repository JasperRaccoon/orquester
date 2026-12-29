//! Connected git accounts. Allowed over remote HTTP, unlike the daemon config: no response ever returns a private key or a token, so an
//! authenticated client can create and bind accounts but cannot exfiltrate key material.
use super::{RequestFieldError, body, end, field_error, given, on, refuse, text, text_field};
use crate::daemon_index::server::ServerContext;
use crate::daemon_index::services::{GitAccounts, present};
use crate::daemon_index::workspaces_meta::read_workspaces_meta;
use fastify::{Payload, Reply, Request};
use orq_providers_1::providers::provider_for;
use orq_root_5::account_error::AccountError;
use rt::json::Value;
use rt::{Result, json};
use serde::Serialize;
use serde_json::Map;
use std::rc::Rc;

/// The `/api/accounts` routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    app.get("/api/accounts", on(ctx, |ctx, _, _| async move { super::answer(&accounts(&ctx, "list")?.list().await?) }));
    app.post("/api/accounts", on(ctx, add));
    app.delete("/api/accounts/:id", on(ctx, remove));
    app.post("/api/accounts/:id/test", on(ctx, |ctx, request, reply| async move {
        let tested = async { accounts(&ctx, "test")?.test(request.param("id")).await };
        settle(&reply, tested.await)
    }));
    // Set/replace an account's provider token (for REST list/create repos). Validated against the account's login; stored at rest (0600),
    // never returned. `tokenExpiresAt` is user-entered (Bitbucket tokens always expire).
    app.post("/api/accounts/:id/token", on(ctx, set_token));
    // Bitbucket DC manual key-upload flow: the user pasted the public key on the instance; verify it landed and clear the pending flag.
    app.post("/api/accounts/:id/confirm-key", on(ctx, |ctx, request, reply| async move {
        let confirmed = async { accounts(&ctx, "confirmKey")?.confirm_key(request.param("id")).await };
        settle(&reply, confirmed.await)
    }));
    // The repos the account can reach (owner/collaborator/org member). 400 if it has no token.
    app.get("/api/accounts/:id/repos", on(ctx, |ctx, request, reply| async move {
        let repos = async { accounts(&ctx, "listRepos")?.list_repos(request.param("id")).await };
        settle(&reply, repos.await)
    }));
    // Owners the account can create repos under: the user + GitHub orgs, Bitbucket Cloud workspaces, or DC projects. 400 if no token.
    app.get("/api/accounts/:id/orgs", on(ctx, |ctx, request, reply| async move {
        let owners = async { accounts(&ctx, "listOwners")?.list_owners(request.param("id")).await };
        settle(&reply, owners.await)
    }));
}

fn accounts(ctx: &ServerContext, method: &str) -> Result<Rc<dyn GitAccounts>> {
    present(&ctx.services.accounts, method)
}

/// The result, 400 for a field of the wrong type, or ACCOUNT_ERROR with an `AccountError`'s status (else 500).
fn settle<T: Serialize>(reply: &Reply, result: Result<T>) -> Result<Payload> {
    match result {
        Ok(value) => super::answer(&value),
        Err(error) if error.is::<RequestFieldError>() => field_error(reply, error),
        Err(error) => refuse(reply, error.downcast_ref::<AccountError>().map_or(500, |error| error.status), "ACCOUNT_ERROR", error.message()),
    }
}

async fn add(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let added = async {
        // An unknown provider is refused by its name, before anything else is looked at.
        if let Some(provider) = given(&body, "provider") {
            provider_for(&json::string(provider))?;
        }
        // An odd field is as good as absent: the service refuses the account by the first one it misses.
        let words = body.as_object().into_iter().flatten().filter(|(_, value)| value.is_string());
        let words: Map<String, Value> = words.map(|(name, value)| (name.clone(), value.clone())).collect();
        accounts(&ctx, "add")?.add(json::from_value(Value::Object(words))?).await
    };
    settle(&reply, added.await)
}

async fn remove(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    let removed = async {
        let meta = read_workspaces_meta(&ctx.resolved.workspaces_meta_file).await;
        let bound: Vec<String> = meta.workspaces.into_iter().filter(|w| w.git_account_id.as_deref() == Some(id)).map(|w| w.name).collect();
        accounts(&ctx, "remove")?.remove(id, &bound).await
    };
    match removed.await {
        Ok(()) => end(&reply, 204),
        error => settle(&reply, error),
    }
}

async fn set_token(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let set = async {
        accounts(&ctx, "setToken")?.set_token(request.param("id"), text_field(&body, "token")?.unwrap_or(""), text(&body, "tokenExpiresAt")).await
    };
    match set.await {
        Ok(()) => end(&reply, 204),
        error => settle(&reply, error),
    }
}
