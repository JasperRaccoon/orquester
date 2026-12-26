//! Port of apps/daemon/src/boxes/providers/ovh.ts
//!
//! OVHcloud Public Cloud (https://eu.api.ovh.com/console/, `/cloud` section).
//! Linux, Linux + GPU, Windows and Windows + GPU boxes, billed hourly.
//!
//! - Auth: an application key/secret and a consumer key, signed per request
//!   (https://help.ovhcloud.com/csm/en-gb-api-getting-started-ovhcloud-api):
//!   `X-Ovh-Signature = "$1$" + sha1(AS+CK+METHOD+URL+BODY+TIMESTAMP joined by "+")`
//!   with the timestamp taken from the API's clock (`GET /auth/time`, once per
//!   adapter call). Three API endpoints: ovh-eu, ovh-ca, ovh-us.
//! - Prices: flavors carry `planCodes.hourly` (and, for third-generation Windows
//!   flavors, `planCodes.license`, a per-vCore licence); the unsigned public
//!   catalog `/order/catalog/public/cloud` prices them in 10⁻⁸ of the
//!   subsidiary's currency, before VAT (EUR for ovh-eu, CAD for ovh-ca, USD for
//!   ovh-us). Older `win-*` flavors include the licence in their own plan price.
//! - Flavors and images exist once per region with per-region ids: size ids are
//!   flavor names and image ids are image names, resolved to ids at create.
//! - Marker: instances carry no tags or metadata in this API, so the `orq-<boxId>`
//!   name is the marker.
//! - Bootstrap: raw (not base64) `userData` — cloud-init on Linux images,
//!   cloudbase-init `#ps1_sysnative` on Windows images. Linux images need an SSH
//!   key: one is registered per box under the box's name and deleted with it.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "OVHcloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::LinuxGpu, BoxKind::Windows, BoxKind::WindowsGpu];

/// What [`ovh_signature`] signs.
#[derive(Clone, Copy, Debug)]
pub struct OvhSignatureInput<'a> {
    pub application_secret: &'a str,
    pub consumer_key: &'a str,
    pub method: &'a str,
    /// The full URL, query included.
    pub url: &'a str,
    /// Exactly as sent; `""` without one.
    pub body: &'a str,
    pub timestamp: &'a str,
}

/// The `X-Ovh-Signature` header: `$1$` + hex SHA-1 of the application secret, consumer key, method, URL, body and timestamp, joined
/// by `+`.
pub fn ovh_signature(input: OvhSignatureInput<'_>) -> String {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "endpoint".into(),
            label: "API endpoint".into(),
            secret: false,
            placeholder: Some("ovh-eu".into()),
            help: Some(
                "ovh-eu (OVHcloud Europe, the default), ovh-ca (OVHcloud Canada and Asia-Pacific) or ovh-us (OVHcloud US)."
                    .into(),
            ),
            optional: Some(true),
        },
        BoxProviderCredentialField {
            id: "applicationKey".into(),
            label: "Application key".into(),
            secret: false,
            placeholder: None,
            help: Some(
                "Create the keys at https://eu.api.ovh.com/createToken/ (ca.api.ovh.com/createToken/ or api.us.ovhcloud.com/createToken/ for those endpoints) with the rights GET, POST, PUT and DELETE on /cloud/project/* (and GET on /cloud/project when the project ID is left empty), validity Unlimited."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "applicationSecret".into(),
            label: "Application secret".into(),
            secret: true,
            placeholder: None,
            help: None,
            optional: None,
        },
        BoxProviderCredentialField {
            id: "consumerKey".into(),
            label: "Consumer key".into(),
            secret: true,
            placeholder: None,
            help: None,
            optional: None,
        },
        BoxProviderCredentialField {
            id: "projectId".into(),
            label: "Project ID".into(),
            secret: false,
            placeholder: Some("32 hexadecimal characters".into()),
            help: Some(
                "The Public Cloud project boxes are created in (shown under the project name in the Control Panel). Leave empty when the account has exactly one project."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`ovh_adapter`].
struct OvhAdapter;

/// TS `ovhAdapter`. It holds no state.
pub fn ovh_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(OvhAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for OvhAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Ovh
    }
    fn label(&self) -> &str {
        "OVHcloud Public Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.ovhcloud.com/en/public-cloud/"
    }
    fn credentials_url(&self) -> &str {
        "https://eu.api.ovh.com/createToken/"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "New Public Cloud projects start with small quotas; GPU flavors in particular may need a quota increase in the Control Panel before they are offered.",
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
