//! Port of apps/daemon/src/boxes/providers/civo.ts
//!
//! Civo (https://www.civo.com/api). Linux boxes only.
//!
//! - Auth: the account API key as a bearer token. Every resource lives in a
//!   region, passed as `region` (query string for reads and deletes, body for
//!   the create).
//! - Prices: `/v2/sizes` has none; the hourly list prices come from
//!   price-tables.ts, matched by size family and vCPU/RAM.
//! - Marker: tags `orquester-box` and `orquester-box=<boxId>` (the create
//!   takes them as one space-separated string); the hostname is the instance
//!   name. Instances are listed per region and filtered here.
//! - Bootstrap: Civo's `script` is a shell script written to
//!   `/usr/local/bin/civo-user-init-script` and run as root at the end of
//!   cloud-init, so it carries `posix_script`, not cloud-config YAML.
//! - Network: the region's default network and default firewall (open to
//!   all); `public_ip: "create"` assigns an ephemeral public IPv4 that Civo
//!   releases with the instance. The root password Civo generates when no SSH
//!   key is given is dropped (no one logs in).
//! - Disk image ids differ per region, so offers name images by their name
//!   (`ubuntu-noble`…) and create resolves the id in the chosen region.
//! - Errors come as `{ code, reason, details? }`; the reason is the message.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Civo";
const API: &str = "https://api.civo.com/v2";

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("In the Civo dashboard open Settings → Profile → Security and copy the API key (regenerate it there if it leaks).".into()),
        optional: None,
    }]
});

/// Civo: [`civo_adapter`].
struct CivoAdapter;

/// TS `civoAdapter`. It holds no state.
pub fn civo_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(CivoAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for CivoAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Civo
    }
    fn label(&self) -> &str {
        "Civo"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::Linux]
    }
    fn website(&self) -> &str {
        "https://www.civo.com"
    }
    fn credentials_url(&self) -> &str {
        "https://dashboard.civo.com/security"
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
