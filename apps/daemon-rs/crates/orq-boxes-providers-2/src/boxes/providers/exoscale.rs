//! Port of apps/daemon/src/boxes/providers/exoscale.ts
//!
//! Exoscale (https://openapi-v2.exoscale.com/). Linux and Windows boxes.
//!
//! - Auth: an IAM API key (`EXO…`) and secret. Every call is signed with
//!   EXO2-HMAC-SHA256 (https://openapi-v2.exoscale.com/#topic-api-request-signature),
//!   implemented here with node:crypto.
//! - The API is per zone (`https://api-<zone>.exoscale.com/v2`): instances live
//!   in one zone, so the ref carries it and listing walks every zone. Instance
//!   types and templates have the same ids in every zone.
//! - Prices: the portal's public price lists (`/api/pricing/opencompute` and
//!   `/api/pricing/licenses`, no auth, the `usd` column) — the instance type,
//!   the root disk per GiB-hour for the disk size Orquester picks, and the
//!   Windows licence (one rate up to 7 vCPUs, another from 8). A public IPv4 is
//!   part of every instance.
//! - Marker: the `orquester-box=<boxId>` label; the instance name is `orq-<boxId>`.
//! - Bootstrap: base64 `user-data` — cloud-init on Linux, cloudbase-init
//!   (`#ps1_sysnative`) on Exoscale's Windows templates.
//! - Create answers with an async operation; the instance id is the
//!   operation's `reference.id`, polled for (with a deadline) when the first
//!   answer does not carry it yet.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Exoscale";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::Windows];

/// How long the adapter polls ([`EXOSCALE_TIMING`]).
#[derive(Debug)]
pub struct ExoscaleTiming {
    pub poll_ms: Cell<i64>,
    pub operation_deadline_ms: Cell<i64>,
}
thread_local! {
    /// TS `exoscaleTiming`: tests set it (`EXOSCALE_TIMING.with(|timing| timing.poll_ms.set(0))`), each for its own thread.
    pub static EXOSCALE_TIMING: ExoscaleTiming =
        const { ExoscaleTiming { poll_ms: Cell::new(2_000), operation_deadline_ms: Cell::new(120_000) } };
}

/// What [`exoscale_authorization`] signs.
#[derive(Clone, Copy, Debug)]
pub struct ExoscaleSignedRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    /// Exactly as sent; `""` without one.
    pub body: &'a str,
}

/// The EXO2-HMAC-SHA256 `Authorization` header for one request: HMAC-SHA256 with the secret over `METHOD path`, the body, the
/// query values (sorted by name), the signed header values (none) and the expiry (Unix seconds), joined by newlines. Fails on an
/// invalid URL.
pub fn exoscale_authorization(api_key: &str, api_secret: &str, request: ExoscaleSignedRequest<'_>, expires: i64) -> Result<String> {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "apiKey".into(),
            label: "API key".into(),
            secret: false,
            placeholder: Some("EXO…".into()),
            help: Some(
                "In the Exoscale Portal open IAM → Keys and add an API key whose role may manage Compute instances. Boxes are created in that organization."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "apiSecret".into(),
            label: "API secret".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "Shown once when the key is created."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`exoscale_adapter`].
struct ExoscaleAdapter;

/// TS `exoscaleAdapter`. It holds no state.
pub fn exoscale_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ExoscaleAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ExoscaleAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Exoscale
    }
    fn label(&self) -> &str {
        "Exoscale"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.exoscale.com"
    }
    fn credentials_url(&self) -> &str {
        "https://portal.exoscale.com/iam/keys"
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
