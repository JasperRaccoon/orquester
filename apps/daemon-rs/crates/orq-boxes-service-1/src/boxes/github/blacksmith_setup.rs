//! Port of apps/daemon/src/boxes/github/blacksmith-setup.ts
//!
//! The GitHub side of the Blacksmith macOS setup (spec §11.2): the [`BlacksmithSetupDriver`] the box settings run step by step, over
//! the control repo client. The token is the Git hosting account's and is only ever sent to the GitHub API.
//!
//! Refusals carry the fix and the page to make it on. Two cases pass with a note instead of blocking, because the token cannot see the
//! answer and the setup's test run will:
//! - the org does not say whether members may create private repos;
//! - the token may not list the org's app installations (not an owner, or no `admin:org`).
use crate::boxes::service::settings::{BlacksmithAdapterSetup, BlacksmithCheck, BlacksmithControlRepo, BlacksmithSetupDriver, EnsureControlRepoOptions};
use async_trait::async_trait;
use orq_boxes_1::boxes::contracts::{ProviderCallOptions, ProviderCredentials};
use orq_boxes_providers_2::boxes::providers::blacksmith::{self, DeviceCacheWarmRequest, DeviceCacheWarmRun, DeviceCacheWarmStatus};
use rt::Result;
use rt::abort::AbortSignal;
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

/// The driver over the GitHub API. It calls the global `rt::fetch`: tests replace that one with `FakeGithub::fetch`.
pub fn create_blacksmith_setup_driver(options: BlacksmithSetupDriverOptions) -> Rc<dyn BlacksmithSetupDriver> {
    Rc::new(GithubSetupDriver { api_url: options.api_url })
}

#[async_trait(?Send)]
impl BlacksmithSetupDriver for GithubSetupDriver {
    async fn check_account(&self, token: &str, signal: AbortSignal) -> Result<BlacksmithCheck> {
        todo!()
    }
    async fn check_org(&self, token: &str, org: &str, signal: AbortSignal) -> Result<BlacksmithCheck> {
        todo!()
    }
    async fn check_app(&self, token: &str, org: &str, signal: AbortSignal) -> Result<BlacksmithCheck> {
        todo!()
    }
    async fn ensure_control_repo(&self, token: &str, org: &str, options: EnsureControlRepoOptions) -> Result<BlacksmithControlRepo> {
        todo!()
    }
    fn adapter_credentials(&self, setup: &BlacksmithAdapterSetup) -> ProviderCredentials {
        todo!()
    }
    async fn dispatch_device_cache_warm(&self, credentials: &ProviderCredentials, request: &DeviceCacheWarmRequest, signal: AbortSignal) -> Result<DeviceCacheWarmRun> {
        blacksmith::dispatch_device_cache_warm(credentials, request, &ProviderCallOptions { signal }).await
    }
    async fn device_cache_warm_status(&self, credentials: &ProviderCredentials, run_id: &str, signal: AbortSignal) -> Result<DeviceCacheWarmStatus> {
        blacksmith::device_cache_warm_status(credentials, run_id, &ProviderCallOptions { signal }).await
    }
}
