//! Port of apps/daemon/src/secret-files/routes.ts
use super::service::{SecretFilesLogger, SecretFilesService};
use fastify::Fastify;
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
    todo!()
}
