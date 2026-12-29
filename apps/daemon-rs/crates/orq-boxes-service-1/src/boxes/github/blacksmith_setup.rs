//! Port of apps/daemon/src/boxes/github/blacksmith-setup.ts
//!
//! The GitHub side of the Blacksmith macOS setup: the [`BlacksmithSetupDriver`] the box settings run step by step, over
//! the control repo client. The token is the Git hosting account's and is only ever sent to the GitHub API.
//!
//! Refusals carry the fix and the page to make it on. Two cases pass with a note instead of blocking, because the token cannot see the
//! answer and the setup's test run will:
//! - the org does not say whether members may create private repos;
//! - the token may not list the org's app installations (not an owner, or no `admin:org`).
use crate::boxes::service::settings::{BlacksmithAdapterSetup, BlacksmithCheck, BlacksmithControlRepo, BlacksmithSetupDriver, EnsureControlRepoOptions};
use async_trait::async_trait;
use super::oidc::github_oidc_audience;
use crate::boxes::service::settings::BlacksmithActionNeeded;
use orq_boxes_1::boxes::contracts::{ProviderCallOptions, ProviderCredentials};
use orq_boxes_github_1::boxes::github::control_repo::{
    self, GithubCallOptions, GithubMembershipState, GithubOrgRole, check_github_account, check_github_token, detect_blacksmith_app, ensure_control_workflows,
    wait_workflow_ready,
};
use orq_boxes_github_1::boxes::github::workflow_template::{BLACKSMITH_CONTROL_REPO_NAME, BLACKSMITH_WORKFLOW_FILE, BlacksmithWorkflowOptions};
use orq_boxes_providers_1::boxes::providers::http::ProviderHttpError;
use orq_boxes_providers_2::boxes::providers::blacksmith::{self, BLACKSMITH_CREDENTIAL_KEYS, DeviceCacheWarmRequest, DeviceCacheWarmRun, DeviceCacheWarmStatus};
use rt::abort::AbortSignal;
use rt::uri::encode_uri_component;
use rt::{Error, Result};
use std::rc::Rc;

const TOKENS_URL: &str = "https://github.com/settings/tokens";

/// Options of [`create_blacksmith_setup_driver`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlacksmithSetupDriverOptions {
    /// Default https://api.github.com.
    pub api_url: Option<String>,
}

struct GithubSetupDriver {
    api_url: Option<String>,
}
impl GithubSetupDriver {
    fn call(&self, token: &str, signal: AbortSignal) -> GithubCallOptions {
        GithubCallOptions { signal, token: token.to_owned(), api_url: self.api_url.clone().filter(|url| !url.is_empty()) }
    }
}

fn action_needed(message: impl Into<String>, action_url: impl Into<String>) -> BlacksmithCheck {
    Err(BlacksmithActionNeeded { message: message.into(), action_url: Some(action_url.into()) })
}

/// The driver over the GitHub API. It calls the global `rt::fetch`: tests replace that one with `FakeGithub::fetch`.
pub fn create_blacksmith_setup_driver(options: BlacksmithSetupDriverOptions) -> Rc<dyn BlacksmithSetupDriver> {
    Rc::new(GithubSetupDriver { api_url: options.api_url })
}

#[async_trait(?Send)]
impl BlacksmithSetupDriver for GithubSetupDriver {
    async fn check_account(&self, token: &str, signal: AbortSignal) -> Result<BlacksmithCheck> {
        let result = match check_github_token(&self.call(token, signal)).await {
            Ok(result) => result,
            Err(error) if error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 401) => {
                return Ok(action_needed("GitHub rejected this account's token; create a new classic token with the repo and workflow scopes.", TOKENS_URL));
            }
            Err(error) => return Err(error),
        };
        if let Some(problem) = result.problem {
            return Ok(action_needed(problem, TOKENS_URL));
        }
        Ok(Ok(Some(format!("Signed in as {}.", result.login))))
    }
    async fn check_org(&self, token: &str, org: &str, signal: AbortSignal) -> Result<BlacksmithCheck> {
        let result = check_github_account(org, &self.call(token, signal)).await?;
        let login = &result.login;
        if let Some(problem) = result.problem {
            let path = encode_uri_component(org);
            let action_url = if result.scopes.is_none() || !result.missing_scopes.is_empty() || result.membership_refusal.is_some() {
                TOKENS_URL.to_owned()
            } else if result.org_role.is_none() {
                format!("https://github.com/orgs/{path}/people")
            } else if result.membership_state == Some(GithubMembershipState::Pending) {
                format!("https://github.com/orgs/{path}/invitation")
            } else {
                format!("https://github.com/organizations/{path}/settings/member_privileges")
            };
            return Ok(action_needed(problem, action_url));
        }
        if result.can_create_repo.is_none() {
            return Ok(Ok(Some(format!(
                "{login} is a member of {org}; GitHub does not say whether members may create private repositories there, so creating the control repo may fail."
            ))));
        }
        let role = if result.org_role == Some(GithubOrgRole::Admin) { "an owner" } else { "a member" };
        Ok(Ok(Some(format!("{login} is {role} of {org}."))))
    }
    async fn check_app(&self, token: &str, org: &str, signal: AbortSignal) -> Result<BlacksmithCheck> {
        let app = detect_blacksmith_app(org, &self.call(token, signal)).await?;
        match app.installed {
            Some(false) => {
                return Ok(action_needed(
                    format!("Install the Blacksmith GitHub App on {org} (an org owner must approve it), then run the checks again."),
                    app.install_url,
                ));
            }
            // Listing installations needs an org owner token with admin:org; members cannot see them. Pass with a note: the test run shows
            // whether Blacksmith picks up the job.
            None => {
                return Ok(Ok(Some(format!(
                    "Could not verify the Blacksmith GitHub App on {org} (only an org owner's token with admin:org can list installed apps). Make sure it is installed: {}",
                    app.install_url
                ))));
            }
            Some(true) => {}
        }
        if app.suspended {
            return Ok(action_needed(
                format!("The Blacksmith GitHub App is suspended on {org}; unsuspend it in the org's GitHub Apps settings."),
                format!("https://github.com/organizations/{}/settings/installations", encode_uri_component(org)),
            ));
        }
        if app.repository_selection.as_deref() == Some("selected") {
            return Ok(Ok(Some(format!(
                "The Blacksmith GitHub App is installed on {org} for selected repositories; include {org}/{BLACKSMITH_CONTROL_REPO_NAME} in them."
            ))));
        }
        Ok(Ok(Some(format!("The Blacksmith GitHub App is installed on {org}."))))
    }
    async fn ensure_control_repo(&self, token: &str, org: &str, options: EnsureControlRepoOptions) -> Result<BlacksmithControlRepo> {
        // The workflow takes the daemon URL as a dispatch input and requests its OIDC token with the URL's origin as audience; its input
        // check accepts https URLs only.
        let audience = github_oidc_audience(&options.daemon_url)?;
        if !audience.starts_with("https://") {
            return Err(Error::new(format!("macOS boxes need the daemon reachable over https; {audience} is not.")));
        }
        let github = self.call(token, options.signal);
        let repo = control_repo::ensure_control_repo(org, &github, None).await?;
        // Over the tailnet, each run joins it first with the federated identity (no secret in the repo).
        ensure_control_workflows(&repo, &BlacksmithWorkflowOptions { tailscale: options.tailscale }, &github).await?;
        wait_workflow_ready(&repo.repository, BLACKSMITH_WORKFLOW_FILE, &github, None).await?;
        Ok(BlacksmithControlRepo { repo: repo.repository, workflow_file: BLACKSMITH_WORKFLOW_FILE.to_owned() })
    }
    fn adapter_credentials(&self, setup: &BlacksmithAdapterSetup) -> ProviderCredentials {
        let keys = &BLACKSMITH_CREDENTIAL_KEYS;
        let mut credentials = vec![(keys.github_token, &setup.token), (keys.org, &setup.org), (keys.repo, &setup.repo)];
        // The adapter re-commits the workflow from the same template the setup committed.
        if let Some(tailscale) = &setup.tailscale {
            credentials.extend([(keys.tailscale_client_id, &tailscale.oauth_client_id), (keys.tailscale_audience, &tailscale.audience)]);
        }
        credentials.into_iter().map(|(key, value)| (key.to_owned(), value.clone())).collect()
    }
    async fn dispatch_device_cache_warm(&self, credentials: &ProviderCredentials, request: &DeviceCacheWarmRequest, signal: AbortSignal) -> Result<DeviceCacheWarmRun> {
        blacksmith::dispatch_device_cache_warm(credentials, request, &ProviderCallOptions { signal }).await
    }
    async fn device_cache_warm_status(&self, credentials: &ProviderCredentials, run_id: &str, signal: AbortSignal) -> Result<DeviceCacheWarmStatus> {
        blacksmith::device_cache_warm_status(credentials, run_id, &ProviderCallOptions { signal }).await
    }
}

#[cfg(test)]
#[path = "blacksmith_setup_test.rs"]
mod blacksmith_setup_test;
