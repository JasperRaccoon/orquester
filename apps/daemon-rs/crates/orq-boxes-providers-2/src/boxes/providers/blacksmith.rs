//! Port of apps/daemon/src/boxes/providers/blacksmith.ts
//!
//! Blacksmith boxes (spec §11.2; Devices phase 2 §2 goal 1): a box is one run of the workflow in
//! the owner's private control repo — macOS on a Blacksmith M4 runner, or Linux on a Blacksmith x64
//! runner (nested virtualization: `/dev/kvm` for Android emulators). There is no provider API key:
//! the service passes the Git hosting account chosen in the Blacksmith setup as credentials
//! `{ githubToken, org, repo }` (repo = `owner/name`; default `<org>/orquester-macos-boxes`), plus
//! the Tailscale identity the runs join with, when they do. The token stays on the host; the run
//! receives only the box id, lifetime, daemon URL, runner label, OS and what to prepare, and
//! authenticates to the daemon with its GitHub OIDC token (`github/oidc.ts`).
//!
//! Each create first re-commits the control repo's workflows whose template changed (phase 2 §5),
//! so orgs set up by an older build pick up new inputs. `dispatch_device_cache_warm` starts the
//! device-cache workflow for the device service.
//!
//! Instance ref: `{ repository, runId, workflowFile, runner, htmlUrl }`.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_boxes_github_1::boxes::github::workflow_template::{BLACKSMITH_MAX_LIFETIME_MINUTES, BlacksmithOs};
use rt::Result;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

const KINDS: &[BoxKind] = &[BoxKind::Macos, BoxKind::Linux];

/// The type of [`BLACKSMITH_CREDENTIAL_KEYS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlacksmithCredentialKeys {
    pub github_token: &'static str,
    pub org: &'static str,
    pub repo: &'static str,
    /// The Tailscale federated identity the runs join the tailnet with (both set, or neither).
    pub tailscale_client_id: &'static str,
    pub tailscale_audience: &'static str,
}
/// Credential keys the service passes (from the Blacksmith setup and the chosen Git hosting account).
pub const BLACKSMITH_CREDENTIAL_KEYS: BlacksmithCredentialKeys = BlacksmithCredentialKeys {
    github_token: "githubToken",
    org: "org",
    repo: "repo",
    tailscale_client_id: "tailscaleClientId",
    tailscale_audience: "tailscaleAudience",
};

/// Blacksmith runners run in one place; the offers show one region.
pub const BLACKSMITH_REGION: &str = "blacksmith";

/// How long a cancel may take before force-cancel, and how long force-cancel may take.
const CANCEL_WAIT_MS: i64 = 90_000;
const FORCE_CANCEL_WAIT_MS: i64 = 120_000;

/// [`blacksmith_adapter`].
struct BlacksmithAdapter;

/// TS `BLACKSMITH_ADAPTER`. It holds no state.
pub fn blacksmith_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(BlacksmithAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for BlacksmithAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Blacksmith
    }
    fn label(&self) -> &str {
        "Blacksmith"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.blacksmith.sh"
    }
    fn credentials_url(&self) -> &str {
        "https://app.blacksmith.sh"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &[]
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "macOS and Linux (x64, with KVM) boxes run as GitHub Actions jobs on Blacksmith in a private repo of your GitHub org. Set it up here with a connected Git hosting account; Blacksmith bills the org.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        Some(BLACKSMITH_MAX_LIFETIME_MINUTES)
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        todo!()
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        todo!()
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        todo!()
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        todo!()
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        todo!()
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        todo!()
    }
}

// Device caches (Devices phase 2 §2 goal 6)

/// What [`dispatch_device_cache_warm`] builds the caches for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmRequest {
    pub os: BlacksmithOs,
    /// A size id of the OS (default: `8vcpu` on Linux, `6vcpu` on macOS).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// An image id of the OS (default: the OS's default image, the one device hosts use).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// A dispatched device-cache run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmRun {
    /// The workflow run id ([`device_cache_warm_status`] takes it).
    pub run_id: String,
    pub html_url: Option<String>,
    pub runner: String,
}

rt::string_enum! {
    /// [`DeviceCacheWarmStatus::state`]: `queued` until a runner picks the job up; `gone` when the run no longer exists.
    pub enum DeviceCacheWarmState { Queued = "queued", Running = "running", Completed = "completed", Gone = "gone" }
}

/// How a device-cache run stands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCacheWarmStatus {
    pub run_id: String,
    pub state: DeviceCacheWarmState,
    /// GitHub's conclusion once completed: `success` means the caches exist now.
    pub conclusion: Option<String>,
    pub html_url: Option<String>,
}

/// Start the device-cache workflow for one OS (re-committing the control repo's workflows first when they are stale). Builds and
/// saves what is missing; caches that exist are only looked up. Bills the org for the run's minutes.
pub async fn dispatch_device_cache_warm(
    credentials: &ProviderCredentials,
    request: &DeviceCacheWarmRequest,
    options: &ProviderCallOptions,
) -> Result<DeviceCacheWarmRun> {
    todo!()
}

/// A device-cache run's state (one GitHub call).
pub async fn device_cache_warm_status(credentials: &ProviderCredentials, run_id: &str, options: &ProviderCallOptions) -> Result<DeviceCacheWarmStatus> {
    todo!()
}
