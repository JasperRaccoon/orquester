//! Port of apps/daemon/src/boxes/providers/ionos.ts
//!
//! IONOS Cloud Compute Engine (https://api.ionos.com/docs/cloud/v6/). Linux boxes only.
//!
//! - Auth: an API token from the DCD Token Manager as a bearer token.
//! - Layout: every box is its own virtual data center (VDC) at the chosen
//!   location, named after the box; inside it a public LAN and one vCPU server
//!   whose boot volume and NIC are created with it. Deleting the VDC deletes
//!   everything in it, so destroy is one call.
//! - Prices: no pricing API; vCPU, RAM and BALANCED storage list prices come
//!   from price-tables.ts (`priceSource: "table"`). Sizes are a curated set of
//!   vCPU Server shapes whose ids encode cores and RAM (`vcpu-2-4`).
//! - Marker: the VDC name `orq-<boxId>`, its description and its labels carry
//!   `orquester-box=<boxId>`; listManaged filters VDCs by them.
//! - Bootstrap: cloud-init `userData` (base64) on the boot volume, which IONOS
//!   allows only at creation and only with a cloud-init capable public image.
//! - Writes are asynchronous: a 202 carries a `Location` header with the
//!   request's status URL. Create waits for the VDC and LAN requests before the
//!   server is added; the server request itself is not awaited (status shows it).
//! - Errors come as `{ httpStatus, messages: [{ errorCode, message }] }`, a
//!   shape the shared helper does not read, so this adapter lifts the message.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "IONOS Cloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux];

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "API token".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "In the Data Center Designer open Menu → Management → Token Manager and generate a token (pick a long TTL; it stops working when it expires). The user needs the Create Data Center privilege; each box is its own virtual data center."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`ionos_adapter`].
struct IonosAdapter;

/// TS `ionosAdapter`. It holds no state.
pub fn ionos_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(IonosAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for IonosAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Ionos
    }
    fn label(&self) -> &str {
        "IONOS Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://cloud.ionos.com/compute"
    }
    fn credentials_url(&self) -> &str {
        "https://dcd.ionos.com/latest/"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "New IONOS Cloud accounts are checked manually (up to 24 hours) before resources can be created, and each contract has resource limits (cores, RAM, storage) that IONOS support raises on request.",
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
