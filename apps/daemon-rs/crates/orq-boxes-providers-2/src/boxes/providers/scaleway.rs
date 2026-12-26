//! Port of apps/daemon/src/boxes/providers/scaleway.ts
//!
//! Scaleway Instances (https://www.scaleway.com/en/developers/api/instance/).
//! Linux and Linux + GPU boxes.
//!
//! - Auth: an IAM API key's secret key in `X-Auth-Token`; resources are created
//!   in the configured Project. The access key is not needed.
//! - Prices: `/products/servers` carries live per-zone hourly prices (EUR);
//!   the root Block Storage volume and the public IPv4 are billed separately
//!   and come from price-tables.ts, so offers say `priceSource: "table"`.
//! - Marker: tags `orquester-box` (the list filter) and `orquester-box=<boxId>`;
//!   the server name is the box name. Every zone is listed: servers are zonal.
//! - Bootstrap: create, then `PATCH /user_data/cloud-init` (raw text), then the
//!   `poweron` action — three calls, so a failure after the create deletes the
//!   stopped server again (it is tagged from the start either way).
//! - Root volume: a Block Storage (`sbs_volume`) volume made from the image.
//!   `terminate` only detaches block volumes, so destroy deletes them through
//!   the Block Storage API once the server is gone. The volume bills on its own,
//!   so a box is gone only once its volumes are too: `status` reads the ref's
//!   volumes after the server has gone, create names and tags the volume like
//!   the server, and `listManaged` lists tagged volumes no server holds (a
//!   destroy cut off between the server and its volume) as instances of their
//!   own (`{ zone, volumeIds }`, no `serverId`), which `destroy` deletes.
//! - Windows is not offered: Scaleway's Windows images run no cloud-init or
//!   cloudbase-init, and their metadata user data is only readable from a
//!   privileged source port, which the images' own PowerShell module documents
//!   as unusable on Windows. Their one automation path is SSH, which Orquester
//!   does not use.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Scaleway";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::LinuxGpu];

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "secretKey".into(),
            label: "Secret key".into(),
            secret: true,
            placeholder: Some("xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx".into()),
            help: Some(
                "IAM → API keys → Generate an API key, and copy the secret key (shown once). The key's user or application needs a policy with InstancesFullAccess and BlockStorageFullAccess on the Project."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "projectId".into(),
            label: "Project ID".into(),
            secret: false,
            placeholder: Some("xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx".into()),
            help: Some(
                "Project settings → Project ID of the Project boxes are created in."
                    .into(),
            ),
            optional: None,
        },
    ]
});

/// [`scaleway_adapter`].
struct ScalewayAdapter;

/// TS `scalewayAdapter`. It holds no state.
pub fn scaleway_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ScalewayAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ScalewayAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Scaleway
    }
    fn label(&self) -> &str {
        "Scaleway"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.scaleway.com/en/virtual-instances/"
    }
    fn credentials_url(&self) -> &str {
        "https://console.scaleway.com/iam/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Scaleway asks for an identity check before most Instance types and every GPU type can be used; after it an account may run one L4-1-24G or L40S-1-48G, while H100 and multi-GPU types need a quota increase from Scaleway support.",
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
