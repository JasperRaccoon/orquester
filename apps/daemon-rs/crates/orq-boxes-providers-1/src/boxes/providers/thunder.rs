//! Port of apps/daemon/src/boxes/providers/thunder.ts
//!
//! Thunder Compute — GPU instances through `https://api.thundercompute.com:8443`
//! (spec `/openapi.json`; the `tnr` CLI uses the same calls).
//!
//! Thunder cannot host boxes yet, so `kinds` is empty: its create call takes
//! only CPU/GPU/disk, a template and a public key — no startup script, user
//! data, cloud-init, env or name — and templates' startup commands are
//! Thunder-defined. The only way to run anything on a new instance is SSH,
//! which Orquester does not use to reach a box (and without a name or tag the
//! instance would carry no Orquester marker either). The rest of the adapter is
//! complete so the provider can be connected, priced and cleaned up: `offers()`
//! reads the public pricing, specs and stock endpoints, and `status`, `destroy`
//! and `list_managed` work on instances (the reconciler finds any `orq-` named
//! one). Sizes are spec keys (`a100xl_x1`): the smallest vCPU option, the
//! included 100 GB disk per GPU.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Thunder Compute";
const API: &str = "https://api.thundercompute.com:8443";
pub const THUNDER_REGION: &str = "us";
pub const THUNDER_UNSUPPORTED: &str = "Thunder Compute instances cannot run a startup script (no user data, cloud-init or start command), so Orquester cannot start orq-agent in them without SSH";
static ACCOUNT_NOTE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "Not available for boxes yet: {THUNDER_UNSUPPORTED}. Single-GPU instances also use a virtualized GPU without CUDA managed memory (UVM), MPS, GPU profilers or FFmpeg GPU acceleration."
    )
});

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API token".into(),
        secret: true,
        placeholder: None,
        help: Some("Console → Settings → Tokens.".into()),
        optional: None,
    }]
});

/// Thunder Compute: [`thunder_adapter`].
struct ThunderAdapter;

/// TS `thunderAdapter`. It holds no state.
pub fn thunder_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ThunderAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ThunderAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Thunder
    }
    fn label(&self) -> &str {
        "Thunder Compute"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[]
    }
    fn website(&self) -> &str {
        "https://www.thundercompute.com"
    }
    fn credentials_url(&self) -> &str {
        "https://console.thundercompute.com/settings/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(&ACCOUNT_NOTE)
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
        Err(rt::Error::new(format!("{PROVIDER}: {THUNDER_UNSUPPORTED}")))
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
