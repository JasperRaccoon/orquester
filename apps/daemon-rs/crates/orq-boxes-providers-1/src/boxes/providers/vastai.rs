//! Port of apps/daemon/src/boxes/providers/vastai.ts
//!
//! vast.ai — a GPU marketplace (`https://console.vast.ai/api/v0`, docs
//! `https://docs.vast.ai/api-reference/`). Instances are Docker containers on
//! hosts' machines: no systemd, no Docker inside.
//!
//! Offers and size ids: `offers()` searches rentable, verified, on-demand,
//! single-GPU offers from hosts with ≥ 98 % reliability, room for the box disk and
//! a CUDA driver new enough for the images below, and returns one size per GPU
//! model at its best price. A size id is the vast.ai `gpu_name` (`RTX 4090`); a
//! region id is a two-letter country code or `any`. `create()` re-runs that same
//! search narrowed to the size (and country) and rents the cheapest offer; when
//! the offer was taken in between (404/410 `no_such_ask`, nothing rented) it tries
//! the next one, up to three. Rents are never retried on any other failure.
//!
//! Bootstrap: `runtype: "ssh"` keeps vast.ai's own init in the container (it keeps
//! the container alive) and runs `onstart`, which vast.ai caps at 4048 characters:
//! `BoxBootstrap.staged_posix_script`, the compact first stage that writes the
//! secrets, joins the tailnet and fetches the rest of the bootstrap from the
//! daemon (a full `posix_script` with Tailscale does not fit). A bootstrap without
//! a staged script sends `posix_script`; either is refused before renting when it
//! is too long. `env` is `BoxBootstrap.env` minus its secrets, which `onstart`
//! already carries. No ports are mapped; `orq-agent` dials out. The marker is the instance `label`
//! (`orq-<boxId>`). Prices (`dph_total`) include the disk's storage.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "vast.ai";
const API: &str = "https://console.vast.ai/api";
pub const VAST_ANY_REGION: &str = "any";

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("Account → Keys → API Keys. Needs instance read/write.".into()),
        optional: None,
    }]
});

/// vast.ai: [`vastai_adapter`].
struct VastaiAdapter;

/// TS `vastaiAdapter`. It holds no state.
pub fn vastai_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(VastaiAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for VastaiAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Vastai
    }
    fn label(&self) -> &str {
        "vast.ai"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://vast.ai"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.vast.ai/manage-keys/"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "GPU boxes are Docker containers on third-party hosts (verified hosts with ≥ 98 % reliability only): no systemd and no Docker inside the box.",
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
