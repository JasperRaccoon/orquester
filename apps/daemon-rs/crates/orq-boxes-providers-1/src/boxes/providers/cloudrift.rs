//! Port of apps/daemon/src/boxes/providers/cloudrift.ts
//!
//! CloudRift — GPU VMs through `https://api.cloudrift.ai/api/v1` (spec
//! `/api-docs/openapi.json`). Every call is a POST with a `{version, data}`
//! envelope; the protocol version is pinned below. Errors come back as plain
//! text — and a 403 for an unknown key quotes the key, so error messages are
//! scrubbed of it before they leave this module.
//!
//! Sizes are instance-type variants (`rtx59-16c-nr.1`), regions are data center
//! names (`us-east-nc-nr-1`) or `any`. VMs boot a CloudRift Ubuntu image with the
//! NVIDIA driver the GPU's kernel modules need (open vs proprietary) and run the
//! bootstrap through `cloudinit_commands` (`detached_start_command`: one line that
//! decodes the base64 `posix_script` into a private file and starts it detached;
//! the command is templated into CloudRift's cloud-init `runcmd`, so it must stay
//! one YAML-safe line). The marker is the instance name `orq-<boxId>` plus the tag
//! `orquester-box=<boxId>`. Prices (`cost_per_hour`) are cents.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "CloudRift";
const API: &str = "https://api.cloudrift.ai/api/v1";

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("Console → Settings → API keys.".into()),
        optional: None,
    }]
});

/// CloudRift: [`cloudrift_adapter`].
struct CloudriftAdapter;

/// TS `cloudriftAdapter`. It holds no state.
pub fn cloudrift_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(CloudriftAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for CloudriftAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Cloudrift
    }
    fn label(&self) -> &str {
        "CloudRift"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://www.cloudrift.ai"
    }
    fn credentials_url(&self) -> &str {
        "https://console.cloudrift.ai/settings/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        None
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
