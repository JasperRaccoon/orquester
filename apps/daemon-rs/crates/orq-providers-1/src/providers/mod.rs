//! Port of apps/daemon/src/providers/index.ts
use orq_api_5::api_pkg::GitProviderId;
use orq_root_5::account_error::AccountError;

pub mod bitbucket_cloud;
pub mod bitbucket_server;
pub mod github;
pub mod rate_gate;
pub mod ttl_cache;
pub mod types;

use bitbucket_cloud::BITBUCKET_CLOUD_PROVIDER;
use bitbucket_server::BITBUCKET_SERVER_PROVIDER;
use github::GITHUB_PROVIDER;
use types::GitProvider;

/// Resolve a provider by its id's text ([`GitProviderId::as_str`]); a route-mapped 400 for an unknown one (a stored account's
/// or a request's id is not validated before it gets here).
pub fn provider_for(id: &str) -> rt::Result<&'static dyn GitProvider> {
    match GitProviderId::from_name(id) {
        Some(GitProviderId::Github) => Ok(&GITHUB_PROVIDER),
        Some(GitProviderId::BitbucketCloud) => Ok(&BITBUCKET_CLOUD_PROVIDER),
        Some(GitProviderId::BitbucketServer) => Ok(&BITBUCKET_SERVER_PROVIDER),
        None => Err(AccountError::new(400, format!("Unknown git provider: {id}")).into()),
    }
}
