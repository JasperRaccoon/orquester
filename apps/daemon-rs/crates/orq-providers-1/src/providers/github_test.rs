//! Port of apps/daemon/src/providers/github.test.ts
use super::GITHUB_PROVIDER;
use crate::providers::types::{AccountUrlContext, CloneUrls, CredentialSpec, GitProvider, ParsedRepo, ProviderCreds, SshProbeResult, UrlContext};

fn repo(owner: &str, repo: &str) -> ParsedRepo {
    ParsedRepo { owner: owner.into(), repo: repo.into() }
}

/// parseRepoUrl accepts https, ssh and shorthand forms
#[test]
fn parse_repo_url_accepts_https_ssh_and_shorthand() {
    let parse = |input: &str| GITHUB_PROVIDER.parse_repo_url(input, &UrlContext::default());
    assert_eq!(parse("https://github.com/o/r"), Some(repo("o", "r")));
    assert_eq!(parse("git@github.com:o/r.git"), Some(repo("o", "r")));
    assert_eq!(parse("o/r"), Some(repo("o", "r")));
    assert_eq!(parse("https://bitbucket.org/o/r"), None);
}

/// credentialSpec and sshProbe match today's behavior
#[test]
fn credential_spec_and_ssh_probe() {
    let ctx = AccountUrlContext { login: "octo".into(), ..Default::default() };
    assert_eq!(GITHUB_PROVIDER.credential_spec(&ctx).unwrap(), CredentialSpec { host: "github.com".into(), username: "octo".into() });
    let probe = GITHUB_PROVIDER.ssh_probe(&ctx).unwrap();
    assert_eq!(probe.target, "git@github.com");
    let greeting = "Hi octo! You've successfully authenticated";
    assert_eq!((probe.parse)(greeting), SshProbeResult { ok: true, login: Some("octo".into()), message: Some(greeting.into()) });
}

/// cloneUrls derives both transports
#[rt::test]
async fn clone_urls_derives_both_transports() {
    let creds = ProviderCreds { token: "t".into(), ..Default::default() };
    assert_eq!(
        GITHUB_PROVIDER.clone_urls(&creds, &repo("o", "r")).await.unwrap(),
        CloneUrls { ssh: Some("git@github.com:o/r.git".into()), https: Some("https://github.com/o/r.git".into()) }
    );
}
