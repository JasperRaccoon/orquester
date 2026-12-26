//! Port of apps/daemon/src/providers/github.ts
//!
//! Token-only GitHub REST helpers + the [`GitProvider`] implementation. No accounts-service dependency: that one reads the token
//! and delegates here. Every call is Bearer auth, `Accept: application/vnd.github+json`, and an account error (400 for 401/403 so
//! the route maps a bad/expired token to a client error, else 502) on any non-2xx. The token appears only in the `Authorization`
//! header: never in a URL, argv, or log line.
use super::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, CredentialSpec, FoundSshKey, GitProvider, KeyUpload,
    ParsedRepo, ProviderCreds, ProviderIdentity, PullRequestInfo, ReleaseInfo, SshProbe, UrlContext,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{OwnerSummary, RepoSummary};

/// github.com.
#[derive(Clone, Copy, Debug, Default)]
pub struct GithubProvider;

/// The provider's one instance (`githubProvider`).
pub static GITHUB_PROVIDER: GithubProvider = GithubProvider;

#[async_trait(?Send)]
impl GitProvider for GithubProvider {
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
    async fn list_releases(
        &self,
        creds: Option<&ProviderCreds>,
        repo: &ParsedRepo,
        opts: &ConditionalListOptions,
    ) -> rt::Result<ConditionalPage<ReleaseInfo>> {
        todo!()
    }
}
