//! Port of apps/daemon/src/repo-identities/routes.ts
use super::safe_fetch::LookupAll;
use super::service::RepoIdentitiesService;
use fastify::Fastify;
use std::rc::Rc;

/// What [`register_repo_identity_routes`] takes.
#[derive(Clone)]
pub struct RepoIdentityRoutesDeps {
    pub service: Rc<RepoIdentitiesService>,
    /// TEST ONLY: the DNS answers of the favicon route's fetches, where the TS tests mock `dns.lookup` itself (its HTTP side is mocked
    /// with `rt::undici::override_agent_dispatch`). The daemon passes `None`: the system's resolver.
    pub lookup: Option<LookupAll>,
}
impl RepoIdentityRoutesDeps {
    /// The daemon's own: every seam at its default.
    pub fn new(service: Rc<RepoIdentitiesService>) -> Self {
        Self { service, lookup: None }
    }
}

/// `/api/repo-identities` (spec 2026-10-18 §2, contracts in `api_pkg::repo_identities`). Both transports, like saved prompts: the bearer
/// hook gates every `/api` route on HTTP, with no `?token=` exemption (the client fetches icons with auth and shows them from a blob
/// URL). Refusals are `{ code, message }` with the contract's statuses; every mutation answers `{ identity }` (null once the repo has
/// neither label nor icon).
pub fn register_repo_identity_routes(app: &Fastify, deps: RepoIdentityRoutesDeps) {
    todo!()
}
