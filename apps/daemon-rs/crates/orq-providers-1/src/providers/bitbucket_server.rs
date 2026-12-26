//! Port of apps/daemon/src/providers/bitbucket-server.ts
//!
//! Bitbucket Server / Data Center ("Bitbucket Enterprise").
//!
//! Everything is instance-relative: `creds.base_url` carries the scheme, host, optional port and any context path
//! (`https://bb.corp.com/bitbucket`). REST lives under `{base}/rest/api/1.0` (plus `{base}/rest/ssh/1.0` for keys) and is
//! authenticated with `Authorization: Bearer <http access token>`: DC 10.x disables Basic auth by default, and Bearer works for
//! personal *and* project/repo tokens.
//!
//! Two DC-specific invariants:
//! - **Never derive clone URLs.** Admins can move the SSH endpoint to a different host/port and the HTTPS URL carries the context
//!   path, so URLs always come from `links.clone[]`.
//! - **TLS may be internal-CA/self-signed.** Every fetch goes through an undici `Agent` seeded with the account's PEM bundle when
//!   `ca_cert_path` is set.
use super::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, CredentialSpec, FoundSshKey, GitProvider, KeyUpload,
    ParsedRepo, ProviderCreds, ProviderIdentity, PullRequestInfo, ReleaseInfo, SshProbe, UrlContext,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{OwnerSummary, RepoSummary};

/// Drop (and close) the pooled dispatcher for a removed account's CA bundle.
pub fn invalidate_dispatcher(ca_cert_path: &str) {
    todo!()
}

/// What an instance's `application-properties` say ([`probe_server`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerProperties {
    pub version: String,
    pub display_name: String,
}

/// Unauthenticated instance probe; also used at connect time for context-path validation (a wrong context path 404s here before
/// the token is ever sent).
pub async fn probe_server(base_url: &str, ca_cert_path: Option<&str>) -> rt::Result<ServerProperties> {
    todo!()
}

/// ed25519 host/user keys need Server ≥ 6.6; older instances get RSA-4096.
pub fn server_version_supports_ed25519(version: &str) -> bool {
    todo!()
}

/// Bitbucket Server / Data Center.
#[derive(Clone, Copy, Debug, Default)]
pub struct BitbucketServerProvider;

/// The provider's one instance (`bitbucketServerProvider`).
pub static BITBUCKET_SERVER_PROVIDER: BitbucketServerProvider = BitbucketServerProvider;

#[async_trait(?Send)]
impl GitProvider for BitbucketServerProvider {
    async fn get_identity(&self, creds: &ProviderCreds) -> rt::Result<ProviderIdentity> {
        todo!()
    }
    async fn upload_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, public_key: &str, label: &str) -> rt::Result<KeyUpload> {
        todo!()
    }
    async fn find_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, public_key: &str) -> rt::Result<Option<FoundSshKey>> {
        todo!()
    }
    async fn remove_ssh_key(&self, creds: &ProviderCreds, identity: &ProviderIdentity, key_id: &str) -> rt::Result<()> {
        todo!()
    }
    async fn list_repos(&self, creds: &ProviderCreds) -> rt::Result<Vec<RepoSummary>> {
        todo!()
    }
    async fn list_owners(&self, creds: &ProviderCreds, identity: &ProviderIdentity) -> rt::Result<Vec<OwnerSummary>> {
        todo!()
    }
    async fn create_repo(&self, creds: &ProviderCreds, identity: &ProviderIdentity, opts: &CreateRepoOpts) -> rt::Result<RepoSummary> {
        todo!()
    }
    fn parse_repo_url(&self, input: &str, ctx: &UrlContext) -> Option<ParsedRepo> {
        todo!()
    }
    async fn clone_urls(&self, creds: &ProviderCreds, r#ref: &ParsedRepo) -> rt::Result<CloneUrls> {
        todo!()
    }
    fn ssh_probe(&self, ctx: &AccountUrlContext) -> Option<SshProbe> {
        todo!()
    }
    fn credential_spec(&self, ctx: &AccountUrlContext) -> rt::Result<CredentialSpec> {
        todo!()
    }
    async fn list_pull_requests(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<PullRequestInfo>> {
        todo!()
    }
    /// Bitbucket has no releases (the editor offers "tag" there).
    async fn list_releases(
        &self,
        _creds: Option<&ProviderCreds>,
        _repo: &ParsedRepo,
        _opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<ReleaseInfo>> {
        Ok(ConditionalPage::unsupported())
    }
}
