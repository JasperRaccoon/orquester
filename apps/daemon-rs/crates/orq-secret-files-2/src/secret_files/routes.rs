//! Port of apps/daemon/src/secret-files/routes.ts
use super::service::{SecretFilesActor, SecretFilesError, SecretFilesLogger, SecretFilesService, actor_of, to_secret_files_error};
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{SecretFilesErrorCode, SecretVaultDetail, SecretVaultResponse, secret_files_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::{CallerPrincipal, USER_PRINCIPAL};
use rt::console::console;
use rt::json::Value;
use serde_json::json;
use std::rc::Rc;

/// What [`register_secret_files_routes`] needs.
#[derive(Clone)]
pub struct SecretFilesRoutesDeps {
    /// The one shared service: both transports register against the same instance.
    pub service: Rc<SecretFilesService>,
    /// `console` when `None`; only `error` is used.
    pub logger: Option<Rc<dyn SecretFilesLogger>>,
}

/// `/api/secret-files/*` (spec 2026-10-19 §9; paths from `secret_files_routes`). Both transports, behind the same bearer hook as
/// every `/api` route: no `?token=` exemption. Every refusal is `{ code, message }` with a `SecretFilesError` code and status; a
/// message never quotes file content, and an unexpected error answers a fixed message (its own is only logged, by name).
///
/// Reads (list, vault, candidates, compare) answer while the plugin is off; every mutation answers 409 `SECRET_FILES_DISABLED`
/// then. Who pushes is `request.principal` (server-stamped: `request.get::<CallerPrincipal>("principal")`, the user when absent):
/// an in-chat agent's version is stamped with its thread.
pub fn register_secret_files_routes(app: &Fastify, deps: SecretFilesRoutesDeps) {
    let context = Rc::new(Context { service: deps.service, logger: deps.logger.unwrap_or_else(console) });

    route(app, &context, Method::Get, secret_files_routes::LIST, async |service, _request| Ok(Payload::json(&service.list().await?)));

    route(app, &context, Method::Get, secret_files_routes::VAULT, async |service, request| {
        let (workspace, repo_key) = vault_query(&request);
        vault(service.get_vault(workspace, repo_key).await)
    });

    route(app, &context, Method::Delete, secret_files_routes::VAULT, async |service, request| {
        let (workspace, repo_key) = vault_query(&request);
        service.delete_vault(workspace, repo_key).await?;
        Ok(Payload::Undefined)
    });

    route(app, &context, Method::Get, secret_files_routes::CANDIDATES, async |service, request| {
        Ok(Payload::json(&service.candidates(&request.query().to_value()).await?))
    });

    route(app, &context, Method::Post, secret_files_routes::SETUP, async |service, request| {
        vault(service.setup(&body_of(&request), actor_in(&request)).await)
    });

    route(app, &context, Method::Put, secret_files_routes::FILES, async |service, request| {
        vault(service.update_files(&body_of(&request), actor_in(&request)).await)
    });

    route(app, &context, Method::Post, secret_files_routes::PUSH, async |service, request| {
        vault(service.push(&body_of(&request), actor_in(&request)).await)
    });

    route(app, &context, Method::Post, secret_files_routes::RESET, async |service, request| {
        vault(service.reset(&body_of(&request), actor_in(&request)).await)
    });

    route(app, &context, Method::Get, secret_files_routes::COMPARE, async |service, request| {
        Ok(Payload::json(&service.compare(&request.query().to_value()).await?))
    });
}

struct Context {
    service: Rc<SecretFilesService>,
    logger: Rc<dyn SecretFilesLogger>,
}
impl Context {
    fn fail(&self, reply: &Reply, error: &rt::Error) -> rt::Result<Payload> {
        let mapped = to_secret_files_error(error);
        if !error.is::<SecretFilesError>() && mapped.code == SecretFilesErrorCode::SecretFilesError {
            self.logger.error(&format!("secret-files: a request failed ({})", error.name()));
        }
        reply.code(mapped.status).send(Payload::Json(json!({ "code": mapped.code, "message": mapped.message })))
    }
}

#[derive(Clone, Copy)]
enum Method {
    Get,
    Post,
    Put,
    /// Answers 204.
    Delete,
}

/// One route: `run`'s answer, or its refusal through [`Context::fail`].
fn route<F>(app: &Fastify, context: &Rc<Context>, method: Method, path: &str, run: F)
where
    F: AsyncFn(Rc<SecretFilesService>, Request) -> rt::Result<Payload> + 'static,
{
    let (context, run) = (context.clone(), Rc::new(run));
    let handler = move |request: Request, reply: Reply| {
        let (context, run) = (context.clone(), run.clone());
        async move {
            match run(context.service.clone(), request).await {
                Ok(_) if matches!(method, Method::Delete) => reply.code(204).send(Payload::Undefined),
                Ok(payload) => Ok(payload),
                Err(error) => context.fail(&reply, &error),
            }
        }
    };
    match method {
        Method::Get => app.get(path, handler),
        Method::Post => app.post(path, handler),
        Method::Put => app.put(path, handler),
        Method::Delete => app.delete(path, handler),
    };
}

fn vault(detail: rt::Result<SecretVaultDetail>) -> rt::Result<Payload> {
    Ok(Payload::json(&SecretVaultResponse { vault: detail? }))
}

/// `workspace` and `repoKey` of the query; `Null` for a missing one.
fn vault_query(request: &Request) -> (Value, Value) {
    let query = request.query().to_value();
    let value = |name: &str| query.get(name).cloned().unwrap_or_default();
    (value("workspace"), value("repoKey"))
}

fn body_of(request: &Request) -> Value {
    request.body_value().unwrap_or_default()
}

fn actor_in(request: &Request) -> SecretFilesActor {
    actor_of(Some(&request.get::<CallerPrincipal>("principal").unwrap_or(USER_PRINCIPAL)))
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
