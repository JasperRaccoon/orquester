//! Port of apps/daemon/src/boxes/providers/linode.ts
//!
//! Akamai Cloud / Linode (https://techdocs.akamai.com/linode-api/reference/api).
//! Linux and Linux + GPU instances.
//!
//! - Auth: a personal access token (Linodes: Read/Write) as a bearer token.
//! - Prices: `/v4/linode/types` carries live hourly USD prices; `region_prices`
//!   overrides the default price in some regions (Jakarta, São Paulo…), so a
//!   type becomes one offer per price.
//! - Availability: user data needs the Metadata service, so only core regions
//!   with the `Metadata` capability are offered. GPU plans also need
//!   `GPU Linodes`, premium plans `Premium Plans`; `/v4/regions/availability`
//!   marks plans sold out in a region.
//! - Marker: tags `orquester-box` (the `X-Filter` on the list) and
//!   `orquester-box=<boxId>`; the label is the instance name.
//! - Bootstrap: cloud-init in `metadata.user_data` (base64). A root password
//!   is mandatory when deploying an image: a random one is generated, sent once
//!   and never kept; the box's throwaway public key goes in `authorized_keys`.
//! - Errors come as `{ errors: [{ field?, reason }] }`; the reasons become the
//!   error message.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Linode";
const API: &str = "https://api.linode.com/v4";

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "token".into(),
        label: "Personal access token".into(),
        secret: true,
        placeholder: None,
        help: Some(
            "Profile → API Tokens → Create a Personal Access Token with Linodes set to Read/Write (everything else may stay No Access).".into(),
        ),
        optional: None,
    }]
});

/// Akamai Cloud (Linode): [`linode_adapter`].
struct LinodeAdapter;

/// TS `linodeAdapter`. It holds no state.
pub fn linode_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(LinodeAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for LinodeAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Linode
    }
    fn label(&self) -> &str {
        "Akamai Cloud (Linode)"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::Linux, BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://www.linode.com"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.linode.com/profile/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("GPU plans need a one-time account review: open a support ticket asking for GPU access before renting a Linux + GPU box.")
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
