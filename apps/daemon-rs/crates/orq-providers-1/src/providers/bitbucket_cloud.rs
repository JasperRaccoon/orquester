//! Port of apps/daemon/src/providers/bitbucket-cloud.ts
//!
//! REST is `https://api.bitbucket.org/2.0` authenticated with **Basic email:token**: Atlassian API tokens are not Bearer
//! credentials. Git over HTTPS uses the fixed username `x-bitbucket-api-token-auth` with the same token. SSH always targets
//! `ssh.bitbucket.org`: the legacy `bitbucket.org` SSH endpoint is retired on 2026-11-12, so clone URLs are rebuilt rather than
//! read from the API (which may still advertise the old host).
use super::types::{
    AccountUrlContext, CloneUrls, ConditionalListOptions, ConditionalPage, CreateRepoOpts, CredentialSpec, FoundSshKey, GitProvider, KeyUpload,
    ParsedRepo, ProviderCreds, ProviderIdentity, PullRequestInfo, ReleaseInfo, SshProbe, UrlContext,
};
use async_trait::async_trait;
use orq_api_5::api_pkg::{OwnerSummary, RepoSummary};

/// Bitbucket Cloud (`bitbucket.org`).
#[derive(Clone, Copy, Debug, Default)]
pub struct BitbucketCloudProvider;

/// The provider's one instance (`bitbucketCloudProvider`).
pub static BITBUCKET_CLOUD_PROVIDER: BitbucketCloudProvider = BitbucketCloudProvider;

#[async_trait(?Send)]
impl GitProvider for BitbucketCloudProvider {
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
