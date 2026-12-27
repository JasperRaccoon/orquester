//! Port of apps/daemon/src/secrets/routes.ts
use super::service::{SecretsError, SecretsLogger, SecretsService, to_secrets_error};
use fastify::{Fastify, Payload, Reply, Request};
use orq_api_5::api_pkg::{SecretResponse, SecretSummary, secrets_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::{CallerPrincipal, USER_PRINCIPAL};
use orq_root_3::recent_projects::describe_project_path;
use rt::Result;
use rt::console::console;
use rt::json::Value;
use rt::path::{basename, join};
use serde_json::json;
use std::rc::Rc;

/// What [`register_secrets_routes`] needs.
#[derive(Clone)]
pub struct SecretsRoutesDeps {
    /// The one shared service: both transports register against the same instance.
    pub service: Rc<SecretsService>,
    /// The workspaces root now (an agent's project is spelled from it).
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    /// Default `console`; only `error` is used.
    pub logger: Option<Rc<dyn SecretsLogger>>,
}

/// An agent principal's project in the stored spelling (`<workspacesDir>/<workspace>/<project>`), or `None` when it has none (""). Its `project_path` is
/// canonical (realpath'd); the stored form is the raw join, as `ProjectSummary.path` spells it.
pub fn agent_project_path(workspaces_dir: &str, canonical: &str) -> Option<String> {
    if canonical.is_empty() {
        return None;
    }
    if let Some(described) = describe_project_path(workspaces_dir, canonical) {
        return Some(join(&[workspaces_dir, &described.workspace, &described.name]));
    }
    // A canonical path under a symlinked workspaces root: the last two segments name it.
    let name = basename(canonical);
    let workspace = basename(&join(&[canonical, ".."]));
    let project = join(&[workspaces_dir, &workspace, &name]);
    describe_project_path(workspaces_dir, &project).map(|_| project)
}

/// `/api/secrets/*` (paths from `secrets_routes`). Both transports, behind the same bearer hook as every `/api` route. Every refusal is
/// `{ code, message }` with a `SecretsErrorCode`; a message never quotes a value, and an unexpected error answers a fixed message (its own is only
/// logged, by name).
///
/// - Reads answer names, scopes and allowed commands to any principal; an agent's list is always its own project's (and the global ones), whatever it
///   asks for.
/// - Every change of a secret or an allowed command is the owner's (`user`): 403 `OWNER_ONLY` else.
/// - Runs have no route: agent chats start, read and cancel them through `DaemonApi` (`secret_run_start` and friends, `wiring.rs`), bound to their own
///   chat.
pub fn register_secrets_routes(app: &Fastify, deps: SecretsRoutesDeps) {
    let context = Rc::new(Context { service: deps.service, logger: deps.logger.unwrap_or_else(console) });

    let workspaces_dir = deps.workspaces_dir;
    let list = route(&context, 200, async move |service, request| {
        let project_path = match principal_of(&request) {
            CallerPrincipal::Agent(agent) => agent_project_path(&workspaces_dir(), &agent.project_path).into(),
            _ => request.query().to_value().get("projectPath").cloned().unwrap_or_default(),
        };
        Ok(Payload::json(&service.list(&project_path).await?))
    });
    app.get(secrets_routes::LIST, list);

    app.post(
        secrets_routes::LIST,
        route(&context, 201, async |service, request| secret(service.create(&body_of(&request), &principal_of(&request)).await)),
    );

    app.put(
        secrets_routes::SECRET,
        route(&context, 200, async |service, request| {
            secret(service.update(request.param("id"), &body_of(&request), &principal_of(&request)).await)
        }),
    );

    app.delete(
        secrets_routes::SECRET,
        route(&context, 204, async |service, request| {
            service.remove(request.param("id"), &principal_of(&request)).await?;
            Ok(Payload::Undefined)
        }),
    );

    app.post(
        secrets_routes::ALLOWED,
        route(&context, 200, async |service, request| {
            secret(service.add_allowed(request.param("id"), &body_of(&request), &principal_of(&request)).await)
        }),
    );

    app.put(
        secrets_routes::ALLOWED_ENTRY,
        route(&context, 200, async |service, request| {
            let (id, entry_id) = (request.param("id"), request.param("entryId"));
            secret(service.update_allowed(id, entry_id, &body_of(&request), &principal_of(&request)).await)
        }),
    );

    app.delete(
        secrets_routes::ALLOWED_ENTRY,
        route(&context, 200, async |service, request| {
            secret(service.remove_allowed(request.param("id"), request.param("entryId"), &principal_of(&request)).await)
        }),
    );
}

struct Context {
    service: Rc<SecretsService>,
    logger: Rc<dyn SecretsLogger>,
}
impl Context {
    fn fail(&self, reply: &Reply, error: &rt::Error) -> Result<Payload> {
        let mapped = to_secrets_error(error);
        if !error.is::<SecretsError>() {
            self.logger.error(&format!("secrets: a request failed ({})", error.name()));
        }
        reply.code(mapped.status).send(Payload::Json(json!({ "code": mapped.code, "message": mapped.message })))
    }
}

/// A handler: `run`'s answer with `status`, or its refusal through [`Context::fail`].
fn route<F>(context: &Rc<Context>, status: i64, run: F) -> impl Fn(Request, Reply) -> rt::LocalBoxFuture<'static, Result<Payload>> + 'static
where
    F: AsyncFn(Rc<SecretsService>, Request) -> Result<Payload> + 'static,
{
    let (context, run) = (context.clone(), Rc::new(run));
    move |request, reply| {
        let (context, run) = (context.clone(), run.clone());
        Box::pin(async move {
            match run(context.service.clone(), request).await {
                Ok(payload) => reply.code(status).send(payload),
                Err(error) => context.fail(&reply, &error),
            }
        })
    }
}

fn secret(summary: Result<SecretSummary>) -> Result<Payload> {
    Ok(Payload::json(&SecretResponse { secret: summary? }))
}

fn body_of(request: &Request) -> Value {
    request.body_value().unwrap_or_default()
}

fn principal_of(request: &Request) -> CallerPrincipal {
    request.get::<CallerPrincipal>("principal").unwrap_or(USER_PRINCIPAL)
}

#[cfg(test)]
#[path = "routes_test.rs"]
mod routes_test;
