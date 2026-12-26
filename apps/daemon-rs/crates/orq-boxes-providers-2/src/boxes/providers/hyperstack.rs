//! Port of apps/daemon/src/boxes/providers/hyperstack.ts
//!
//! Hyperstack (NexGen Cloud) — GPU VMs through the Infrahub API
//! (`https://infrahub-api.nexgencloud.com/v1`, spec
//! `https://infrahub-api-doc.nexgencloud.com/api.json`). Full VMs with
//! cloud-init: the bootstrap is `BoxBootstrap.cloudInit` as `user_data`.
//!
//! Sizes are flavor names (`n3-RTX-A6000x1`); regions are Hyperstack regions
//! (`CANADA-1`). A VM needs an environment and a key pair: Orquester keeps one
//! environment per region (`orquester-<region>`, created on first use, free) and
//! imports a key pair per box (`orq-<boxId>`, the request's throwaway public key),
//! deleted with the box. The VM gets a public IP so it has a route out (no inbound
//! rules are added; `orq-agent` dials out) and a label `orquester-box=<boxId>`
//! besides the name `orq-<boxId>`. No volumes: the flavor's root disk goes with
//! the VM. Prices come from `/pricebook` (GPU entry × count + the public IP),
//! falling back to the bundled table.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Hyperstack";
const KINDS: &[BoxKind] = &[BoxKind::LinuxGpu];

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "apiKey".into(),
            label: "API key".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "Console → API Keys → Generate."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`hyperstack_adapter`].
struct HyperstackAdapter;

/// TS `hyperstackAdapter`. It holds no state.
pub fn hyperstack_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(HyperstackAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for HyperstackAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Hyperstack
    }
    fn label(&self) -> &str {
        "Hyperstack"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.hyperstack.cloud"
    }
    fn credentials_url(&self) -> &str {
        "https://console.hyperstack.cloud/api-keys"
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

/// The environment boxes of a region are created in: `orquester-<region>`, as Hyperstack allows names.
pub fn hyperstack_environment_name(region: &str) -> String {
    todo!()
}

/// The newest Ubuntu image with a CUDA driver: highest Ubuntu release, then highest CUDA.
pub fn pick_hyperstack_image(names: &[impl AsRef<str>]) -> Option<String> {
    todo!()
}
