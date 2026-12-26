//! Port of apps/daemon/src/boxes/providers/jarvislabs.ts
//!
//! Jarvislabs.ai — GPU instances through the backend the official `jarvislabs`
//! SDK/CLI uses (OpenAPI at `https://backendn.jarvislabs.net/openapi.json`).
//! Each region has its own host: create and destroy go to the instance's region
//! host, account-wide reads (instances, scripts, balance, prices) to the default
//! (Noida) host. Many failures come back as HTTP 200 with `success: false` or
//! without the expected id, so bodies are checked, not only statuses.
//!
//! Instances are containers from Jarvislabs templates (no systemd, no Docker
//! inside); boxes use the `pytorch` template (Ubuntu, curl, bash). The bootstrap
//! is a Jarvislabs startup script: uploaded per box (`orq-<boxId>`), passed by id
//! at create, run as root on launch, deleted with the box; it starts
//! `posix_script` detached. Sizes are Jarvislabs `gpu_type`s (1 GPU), regions
//! their region names; prices come live from `misc/server_meta`, with the bundled
//! table as fallback. The marker is the instance name `orq-<boxId>` (Jarvislabs
//! allows 40 characters; longer names are cut, and their box id is left to the
//! box record).
use super::gpu_common::detached_start_command;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Jarvislabs";

/// Region → its API host.
pub static JARVIS_HOSTS: LazyLock<IndexMap<&'static str, &'static str>> = LazyLock::new(|| {
    IndexMap::from([
        ("india-noida-01", "https://backendn.jarvislabs.net/"),
        ("india-chennai-01", "https://backendc.jarvislabs.net/"),
        ("europe-01", "https://backendeu.jarvislabs.net/"),
    ])
});
pub const JARVIS_STORAGE_GB: f64 = 100.0;

/// What [`multipart_script`] makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultipartScript {
    pub body: String,
    pub content_type: String,
}

/// `multipart/form-data` with one file field, as `scripts/add` wants (the HTTP helper sends strings as is).
pub fn multipart_script(content: &str, filename: &str) -> MultipartScript {
    todo!()
}

/// The startup script Jarvislabs runs: start `posix_script` detached so the container start is not held up.
pub fn jarvis_startup_script(posix_script: &str) -> String {
    format!("#!/bin/bash\n{}\n", detached_start_command(posix_script))
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some("Settings → API keys.".into()),
        optional: None,
    }]
});

/// Jarvislabs: [`jarvislabs_adapter`].
struct JarvislabsAdapter;

/// TS `jarvislabsAdapter`. It holds no state.
pub fn jarvislabs_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(JarvislabsAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for JarvislabsAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Jarvislabs
    }
    fn label(&self) -> &str {
        "Jarvislabs"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::LinuxGpu]
    }
    fn website(&self) -> &str {
        "https://jarvislabs.ai"
    }
    fn credentials_url(&self) -> &str {
        "https://jarvislabs.ai/settings/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("GPU boxes are Jarvislabs template containers (no systemd, no Docker inside). Regions are in India and Europe.")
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
