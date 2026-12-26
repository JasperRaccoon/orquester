//! Port of apps/daemon/src/boxes/providers/digitalocean.ts
//!
//! DigitalOcean (https://docs.digitalocean.com/reference/api/digitalocean/).
//! Linux and Linux + GPU Droplets.
//!
//! - Auth: a personal access token as a bearer token. Custom scopes need
//!   droplet create/read/delete, ssh_key create/read/delete, tag create/read,
//!   sizes, regions and image read.
//! - Prices: `/v2/sizes` carries live hourly USD prices and the regions each
//!   size can be created in.
//! - Marker: tags `orquester-box` (the list filter, `tag_name=`) and
//!   `orquester-box:<boxId>` (DO tag names allow only letters, digits, `:`,
//!   `-` and `_`, so the value follows a colon instead of `=`).
//! - Bootstrap: cloud-init `user_data` (plain text, ≤ 64 KiB).
//! - SSH key: a Droplet created without one gets a root password that DO
//!   emails to the account owner, once per box. To avoid that mail the box's
//!   throwaway public key is registered as an account key named after the box
//!   and deleted with it.
//! - GPU Droplets boot DO's AI/ML-ready image (drivers and CUDA preinstalled);
//!   its slug depends on the plan (single NVIDIA GPU, 8 NVIDIA GPUs, AMD), so
//!   the offered image is a virtual id resolved per size at create.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "DigitalOcean";
const API: &str = "https://api.digitalocean.com/v2";

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "API token".into(),
            secret: true,
            placeholder: Some("dop_v1_…".into()),
            help: Some("API → Tokens → Generate New Token. Full Access works; with custom scopes grant droplet (create, read, delete), ssh_key (create, read, delete), tag (create, read), sizes, regions and image read. Boxes go into the team's default project.".into()),
            optional: None,
        },
    ]
});

/// DigitalOcean: [`digitalocean_adapter`].
struct DigitaloceanAdapter;

/// TS `digitaloceanAdapter`. It holds no state.
pub fn digitalocean_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(DigitaloceanAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for DigitaloceanAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Digitalocean
    }
    fn label(&self) -> &str {
        "DigitalOcean"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::Linux, BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://www.digitalocean.com"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.digitalocean.com/account/api/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "GPU Droplets depend on the account's resource tier (new accounts may have a GPU limit of 0): request an increase in the control panel, and ask support for access before using AMD GPUs.",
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
