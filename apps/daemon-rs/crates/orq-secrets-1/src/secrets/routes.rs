//! Port of apps/daemon/src/secrets/routes.ts
use super::service::{SecretsLogger, SecretsService};
use fastify::Fastify;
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
    todo!()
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
    todo!()
}
