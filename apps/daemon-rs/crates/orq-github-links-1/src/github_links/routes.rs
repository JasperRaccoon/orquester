//! Port of apps/daemon/src/github-links/routes.ts
use super::service::GitHubLinkPreviews;
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_git_hub_link_routes`] needs.
#[derive(Clone)]
pub struct GitHubLinkRoutesDeps {
    /// The one shared service: both transports register against the same instance.
    pub service: Rc<dyn GitHubLinkPreviews>,
}

/// In UTF-16 units.
const URL_MAX: usize = 4096;
/// In UTF-16 units.
const PROJECT_PATH_MAX: usize = 4096;

/// `GET /api/github/link-preview?url=&projectPath=` (contracts in `api_pkg::forge_links`). Both transports; the bearer hook gates it on
/// HTTP like every `/api` route. The URL is re-parsed here with the UI's own parser, so the only GitHub reads a client can cause are the
/// PR, issue or commit a GitHub link names. Refusals are `{ code, message, retryAfterMs? }`; a 429 also carries `Retry-After`.
pub fn register_git_hub_link_routes(app: &Fastify, deps: GitHubLinkRoutesDeps) {
    todo!()
}
