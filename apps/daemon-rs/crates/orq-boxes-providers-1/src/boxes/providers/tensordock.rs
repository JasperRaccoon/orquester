//! Port of apps/daemon/src/boxes/providers/tensordock.ts
//!
//! TensorDock — GPU VMs through the v2 API (`https://dashboard.tensordock.com/api/v2`,
//! docs `/api/docs/*`). Full VMs with cloud-init, so the bootstrap is cloud-init.
//!
//! Linux + GPU only. TensorDock's one Windows image (`windows10`) runs no
//! first-boot script: `cloud_init` is Linux cloud-config only, the Windows deploy
//! takes nothing but an administrator password, and there is no snapshot API to
//! build a prepared image (spec §11.1, spike 6). Without an unattended way to
//! start `orq-agent`, Windows + GPU stays with OVHcloud.
//!
//! Sizes: one per GPU model (`v0Name`, e.g. `geforcertx4090-pcie-24gb`), always
//! 1 GPU with [`TENSORDOCK_VCPU`] vCPU, [`TENSORDOCK_RAM_GB`] GB RAM and
//! [`TENSORDOCK_STORAGE_GB`] GB disk (TensorDock's minimum), priced from the
//! live per-location rates. Regions are location ids, or `any` for the cheapest
//! location with that GPU at create time. Instances carry no tags: the marker is
//! the instance name `orq-<boxId>`.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use serde_json::Value;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "TensorDock";
const API: &str = "https://dashboard.tensordock.com/api/v2";
pub const TENSORDOCK_ANY_REGION: &str = "any";
pub const TENSORDOCK_VCPU: f64 = 8.0;
pub const TENSORDOCK_RAM_GB: f64 = 32.0;
pub const TENSORDOCK_STORAGE_GB: f64 = 100.0;
pub const TENSORDOCK_DEFAULT_IMAGE: &str = "ubuntu2404";
/// Where cloud-init writes the bootstrap; root-only.
const BOOTSTRAP_PATH: &str = "/root/.orq-bootstrap.sh";

/// Hourly USD of the fixed size on this location: GPU + vCPU + RAM + storage rates. `gpu`: a location's GPU entry, as sent.
pub fn tensordock_hourly(gpu: &Value) -> Option<f64> {
    todo!()
}

/// cloud-init as TensorDock's object form: write the bootstrap root-only, start it detached.
pub fn tensordock_cloud_init(posix_script: &str) -> Value {
    serde_json::json!({
        "write_files": [{ "path": BOOTSTRAP_PATH, "content": posix_script, "owner": "root:root", "permissions": "0700" }],
        "runcmd": [format!("nohup sh {BOOTSTRAP_PATH} >/var/log/orq-bootstrap.log 2>&1 &")],
    })
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some("Developers → API tokens.".into()),
        optional: None,
    }]
});

/// TensorDock: [`tensordock_adapter`].
struct TensordockAdapter;

/// TS `tensordockAdapter`. It holds no state.
pub fn tensordock_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(TensordockAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for TensordockAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Tensordock
    }
    fn label(&self) -> &str {
        "TensorDock"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://tensordock.com"
    }
    fn credentials_url(&self) -> &str {
        "https://dashboard.tensordock.com/developers"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Linux + GPU only: TensorDock's Windows 10 image runs no first-boot script, so Orquester cannot start a Windows box unattended (Windows + GPU uses OVHcloud). Deploys need at least $1 of balance.",
        )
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
