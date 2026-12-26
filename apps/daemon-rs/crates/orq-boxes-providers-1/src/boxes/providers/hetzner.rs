//! Port of apps/daemon/src/boxes/providers/hetzner.ts
//!
//! Hetzner Cloud (https://docs.hetzner.cloud/reference/cloud). Linux boxes only.
//!
//! - Auth: a project API token (Read & Write) as a bearer token.
//! - Prices: `/server_types` carries per-location prices and `/pricing` the
//!   primary IPv4 price, both in EUR (`gross` = what the account pays).
//! - Marker: the `orquester-box=<boxId>` label; `label_selector` lists them.
//! - Bootstrap: cloud-init `user_data`. The primary IPs a create allocates are
//!   `auto_delete`, so deleting the server releases them too.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Hetzner";
const API: &str = "https://api.hetzner.cloud/v1";

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "token".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some(
            "In the Hetzner Console open a project → Security → API tokens and generate a Read & Write token. Boxes are created in that project."
                .into(),
        ),
        optional: None,
    }]
});

/// Hetzner Cloud: [`hetzner_adapter`].
struct HetznerAdapter;

/// TS `hetznerAdapter`. It holds no state.
pub fn hetzner_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(HetznerAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for HetznerAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Hetzner
    }
    fn label(&self) -> &str {
        "Hetzner Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::Linux]
    }
    fn website(&self) -> &str {
        "https://www.hetzner.com/cloud"
    }
    fn credentials_url(&self) -> &str {
        "https://console.hetzner.cloud/projects"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("New Hetzner accounts may be asked for an ID check before the first server can be created.")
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
