//! Port of apps/daemon/src/boxes/providers/morph.ts
//!
//! Morph Cloud (https://cloud.morph.so/docs/api-reference, OpenAPI
//! https://cloud.morph.so/api/openapi.json). Linux boxes only.
//!
//! - Auth: an API key as a bearer token.
//! - Prices: none in the API; Morph bills MCUs (price-tables.ts). Morph has no
//!   region choice, so there is one region offer.
//! - Instances start from snapshots. Each size gets one snapshot of the base
//!   image, created once and found again by its `digest`
//!   (`orquester-<image>-<vcpus>c-<memory>m-<disk>d`); boxes share it, so
//!   destroy leaves it (a pristine base image costs ~nothing to keep).
//! - Marker: instance metadata `orquester-box=<boxId>` and `name=orq-<boxId>`.
//!   The list filter matches exact metadata values only, so `list_managed` lists
//!   all instances and keeps the marked ones.
//! - Bootstrap: Morph has no user data. Once the instance is ready, one `exec`
//!   (run over SSH, no stdin) writes `posix_script` to a file from base64 and
//!   starts it detached (`setsid nohup`), installing curl first on images that
//!   have neither curl nor wget. The exec API takes only argv, so the script
//!   text — bootstrap token included — is visible in the box's own process
//!   list for the few milliseconds the writer runs; the token is single-use.
//!   The script deletes its file as soon as it starts (`self_deleting_script`).
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Morph";
const API: &str = "https://cloud.morph.so/api";
/// The `sh -c` program the bootstrap exec runs (see the header), as argv.
pub fn bootstrap_command(posix_script: &str) -> Vec<String> {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("In the Morph Cloud console open API Keys and create a key (the value the SDK reads as MORPH_API_KEY).".into()),
        optional: None,
    }]
});

/// Morph Cloud: [`morph_adapter`].
struct MorphAdapter;

/// TS `morphAdapter`. It holds no state.
pub fn morph_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(MorphAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for MorphAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Morph
    }
    fn label(&self) -> &str {
        "Morph Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::Linux]
    }
    fn website(&self) -> &str {
        "https://cloud.morph.so"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.morph.so/web/keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("Morph bills compute in MCUs ($0.05 each) from the account's credits; a plan's included MCUs make boxes cheaper than shown.")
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
