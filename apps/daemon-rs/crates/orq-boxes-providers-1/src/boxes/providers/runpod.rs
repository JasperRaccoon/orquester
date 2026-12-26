//! Port of apps/daemon/src/boxes/providers/runpod.ts
//!
//! RunPod — GPU pods through the REST API v2 (`https://api.runpod.io/v2`, spec:
//! `/v2/openapi.json`; the GraphQL/v1 API retires 2026-11-15 and is not used).
//!
//! A pod is a Docker container (no systemd, no Docker inside), so the bootstrap
//! is the container's ENTRYPOINT (`BoxBootstrap.container_command`) with
//! `BoxBootstrap.env`; no ports are exposed — `orq-agent` dials out.
//!
//! Size ids are `<cloud>:<gpuTypeId>` (`community:NVIDIA GeForce RTX 4090`): one
//! GPU of that catalog type on RunPod's community or secure cloud. Region ids are
//! data center ids (`EU-RO-1`) or `any` (the scheduler picks; the only choice on
//! community cloud, whose stock is not reported per data center). Pods carry no
//! labels: the marker is the pod name `orq-<boxId>` plus an `ORQUESTER_BOX_ID`
//! env var.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "RunPod";
const API: &str = "https://api.runpod.io/v2";
pub const RUNPOD_ANY_REGION: &str = "any";
pub const RUNPOD_DEFAULT_IMAGE: &str = "runpod/base:1.4.1-cuda1281-ubuntu2404";

rt::string_enum! {
    /// RunPod's two clouds.
    pub enum RunpodCloud { Community = "COMMUNITY", Secure = "SECURE" }
}

/// What [`parse_runpod_size`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunpodSize {
    pub cloud: RunpodCloud,
    pub gpu_id: String,
}

/// `community:<gpu id>` → its parts; fails on anything else.
pub fn parse_runpod_size(size: &str) -> Result<RunpodSize> {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: Some("rpa_…".into()),
        help: Some("Settings → API Keys. Read/Write access (or restricted with Pods read/write).".into()),
        optional: None,
    }]
});

/// RunPod: [`runpod_adapter`].
struct RunpodAdapter;

/// TS `runpodAdapter`. It holds no state.
pub fn runpod_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(RunpodAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for RunpodAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Runpod
    }
    fn label(&self) -> &str {
        "RunPod"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://www.runpod.io"
    }
    fn credentials_url(&self) -> &str {
        "https://console.runpod.io/user/settings"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("GPU boxes are RunPod pods (Docker containers): no systemd and no Docker inside the box.")
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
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
