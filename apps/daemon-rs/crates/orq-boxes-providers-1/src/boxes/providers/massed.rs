//! Port of apps/daemon/src/boxes/providers/massed.ts
//!
//! Massed Compute — GPU VMs through `https://vm.massedcompute.com/api/v1` (spec
//! `vm-docs.massedcompute.com/api/v1`; not `api.massedcompute.com`).
//!
//! Sizes are inventory product names (`gpu_1x_l40`), regions are region names
//! (`us-central-3`) or `any`, images are Massed `vm_image_id`s. Launch takes SSH
//! keys by registered name, so each box imports its throwaway public key as
//! `orq-<boxId>` and deletes it on destroy. The bootstrap runs from the launch
//! `command` ("the command you want to run on startup") as one detached line
//! (`detached_start_command`). There are no tags: the marker is the instance name
//! `orq-<boxId>`. Prices are the inventory's `price_cents_per_hour`.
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

const PROVIDER: &str = "Massed Compute";
const API: &str = "https://vm.massedcompute.com/api/v1";
pub const MASSED_ANY_REGION: &str = "any";

/// What [`massed_gpu`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MassedGpu {
    pub model: String,
    pub count: i64,
}

/// `gpu_2x_h100_sxm5` / "2x H100 SXM5" → model and count.
pub fn massed_gpu(name: &str, description: Option<&str>) -> Option<MassedGpu> {
    todo!()
}

/// The newest Ubuntu image: highest version in the name, else the first image. `images`: the API's (`vm_image_id`, `vm_image_name`,
/// `vm_image_description`), as sent.
pub fn pick_massed_image(images: &[Value]) -> Option<f64> {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some("Settings → API → create a token with Full access (launch and terminate).".into()),
        optional: None,
    }]
});

/// Massed Compute: [`massed_adapter`].
struct MassedAdapter;

/// TS `massedAdapter`. It holds no state.
pub fn massed_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(MassedAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for MassedAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Massed
    }
    fn label(&self) -> &str {
        "Massed Compute"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://massedcompute.com"
    }
    fn credentials_url(&self) -> &str {
        "https://vm.massedcompute.com/settings/api"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Launching needs a billing method with auto-recharge set up in the Massed Compute dashboard; the recharge amount also caps how many instances can run.",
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
