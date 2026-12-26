//! Port of apps/daemon/src/boxes/providers/fly.ts
//!
//! Fly.io Machines (https://fly.io/docs/machines/api/, OpenAPI
//! https://docs.machines.dev/openapi.json). Linux boxes only.
//!
//! - Auth: an org or personal token. Tokens printed by `fly tokens create`
//!   start with `FlyV1 ` and are sent as they are; anything else is sent as a
//!   bearer token.
//! - Prices: no pricing API; price-tables.ts carries the pricing page's
//!   calculator constants and per-region multipliers. Regions are live
//!   (`/v1/platform/regions`, which answers `Regions` with a capital R although
//!   the OpenAPI document says `regions`).
//! - One Fly app per box, named `request.name` (`orq-<boxId>`): app names are
//!   global across Fly, so a name taken by another account fails the create
//!   with that message. The Machine carries the `orquester-box` metadata key;
//!   apps have no tags, so `listManaged` lists the org's apps by name.
//!   Destroying the app (`force`) destroys its Machine with it.
//! - Bootstrap: Fly Machines run the image under Fly's own init (no systemd).
//!   `posixScript` is written into the Machine as a file (`config.files`, so the
//!   bootstrap token stays out of the Machine's argv) and `init.exec` runs it
//!   in the foreground as the Machine's main process. The default image is
//!   `buildpack-deps:noble-scm` (Docker official: Ubuntu 24.04 with curl, wget,
//!   git and CA certificates), because plain `ubuntu` has no way to download
//!   `orq-agent`. No IP is allocated: `orq-agent` dials out, and Machines reach
//!   the internet without one.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Fly.io";
const KINDS: &[BoxKind] = &[BoxKind::Linux];

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "Access token".into(),
            secret: true,
            placeholder: Some("FlyV1 fm2_…".into()),
            help: Some(
                "An org token from `fly tokens create org` (or the dashboard's Tokens page). Paste it whole, including the `FlyV1 ` prefix."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "orgSlug".into(),
            label: "Organization slug".into(),
            secret: false,
            placeholder: Some("personal".into()),
            help: Some(
                "The organization boxes are created in (`fly orgs list`). Leave empty for your personal organization."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`fly_adapter`].
struct FlyAdapter;

/// TS `flyAdapter`. It holds no state.
pub fn fly_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(FlyAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for FlyAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Fly
    }
    fn label(&self) -> &str {
        "Fly.io Machines"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://fly.io"
    }
    fn credentials_url(&self) -> &str {
        "https://fly.io/dashboard/personal/tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Fly.io asks for a credit card before an organization can run Machines. Each box is its own Fly app, named orq-<box id>.",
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
