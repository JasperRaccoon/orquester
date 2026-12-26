//! Port of apps/daemon/src/boxes/providers/oracle.ts
//!
//! Oracle Cloud Infrastructure (Core Services API 20160918,
//! https://docs.oracle.com/en-us/iaas/api/#/en/iaas/20160918/). Linux and
//! Windows boxes, commercial realm (`oc1`, `*.oraclecloud.com`) only.
//!
//! - Auth: an API signing key of an IAM user. Every request carries an HTTP
//!   signature (https://docs.oracle.com/en-us/iaas/Content/API/Concepts/signingrequests.htm):
//!   RSA-SHA256 over `date (request-target) host`, plus `content-length
//!   content-type x-content-sha256` for POST/PUT/PATCH, signed here with
//!   node:crypto over the exact body string that is sent.
//! - Regions: the configured region only; its availability domains are the
//!   offer "regions" (LaunchInstance needs one, and capacity — A1 above all —
//!   differs per AD). Shapes come per AD from ListShapes.
//! - Sizes: flex shapes only, as a curated set of shape configs whose ids
//!   encode them (`VM.Standard.E5.Flex:2:16` = 2 OCPUs, 16 GB).
//! - Prices: Oracle's public price list API (no auth) per OCPU-hour and
//!   GB-hour, the Windows OS fee per OCPU-hour, and the boot volume (Balanced,
//!   10 VPUs/GB) per GB-month; the bundled table in price-tables.ts when the
//!   price list is unreachable. Ephemeral public IPs are free.
//! - Network: one shared VCN `orquester-boxes` per compartment with an internet
//!   gateway, a 0.0.0.0/0 route and one public regional subnet, found by name
//!   or created on the first create and reused (VCNs cost nothing). Its
//!   security list allows all egress and only ICMP "fragmentation needed"
//!   ingress: orq-agent dials out, nothing dials in. It is never deleted.
//! - Marker: freeform tag `orquester-box=<boxId>`; ListInstances has no tag
//!   filter, so listManaged lists the compartment and filters.
//! - Bootstrap: `metadata.user_data` = base64 cloud-init (Linux, with the
//!   required `ssh_authorized_keys`) or base64 cloudbase-init `#ps1_sysnative`
//!   (OCI's Windows images run cloudbase-init). OCI generates the Windows
//!   `opc` password, readable through GetWindowsInstanceInitialCredentials
//!   only once the instance runs, so create returns none.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use rt::crypto::KeyObject;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Oracle Cloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::Windows];

/// The key OCI requests are signed with.
#[derive(Clone)]
pub struct OciSigningKey {
    /// `<tenancy OCID>/<user OCID>/<key fingerprint>`.
    pub key_id: String,
    pub private_key: KeyObject,
}

/// The headers that sign one OCI request (`date`, `authorization`, and for POST/PUT/PATCH the body headers). `body` must be the
/// exact string sent. `host` is signed from the URL and not returned: fetch sends it itself. Fails on an invalid URL or key.
pub fn oci_signed_headers(key: &OciSigningKey, method: &str, url: &str, body: Option<&str>, date: &str) -> Result<IndexMap<String, String>> {
    todo!()
}

/// OCI's key fingerprint: MD5 of the DER public key, colon-separated hex.
pub fn oci_key_fingerprint(key: &KeyObject) -> Result<String> {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "tenancyOcid".into(),
            label: "Tenancy OCID".into(),
            secret: false,
            placeholder: Some("ocid1.tenancy.oc1..aaaa…".into()),
            help: Some(
                "Profile menu → Tenancy: copy the OCID. Also shown in the configuration preview after adding an API key."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "userOcid".into(),
            label: "User OCID".into(),
            secret: false,
            placeholder: Some("ocid1.user.oc1..aaaa…".into()),
            help: Some(
                "Profile menu → My profile: copy the OCID of the user the API key belongs to."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "fingerprint".into(),
            label: "Key fingerprint".into(),
            secret: false,
            placeholder: Some("12:34:56:78:9a:bc:de:f0:12:34:56:78:9a:bc:de:f0".into()),
            help: Some(
                "My profile → API keys → Add API key (generate a key pair and download the private key); the fingerprint is listed next to the key."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "privateKey".into(),
            label: "Private key (PEM)".into(),
            secret: true,
            placeholder: Some("-----BEGIN PRIVATE KEY-----".into()),
            help: Some(
                "The whole unencrypted private key file downloaded when the API key was added, including the BEGIN and END lines."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "region".into(),
            label: "Region".into(),
            secret: false,
            placeholder: Some("eu-frankfurt-1".into()),
            help: Some(
                "The region identifier boxes run in (one of the tenancy's subscribed regions), e.g. eu-frankfurt-1 or us-ashburn-1."
                    .into(),
            ),
            optional: None,
        },
        BoxProviderCredentialField {
            id: "compartmentOcid".into(),
            label: "Compartment OCID".into(),
            secret: false,
            placeholder: Some("ocid1.compartment.oc1..aaaa…".into()),
            help: Some(
                "Where boxes and the shared orquester-boxes network are created. Empty = the tenancy's root compartment. The user needs to manage instances and virtual networks there."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`oracle_adapter`].
struct OracleAdapter;

/// TS `oracleAdapter`. It holds no state.
pub fn oracle_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(OracleAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for OracleAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Oracle
    }
    fn label(&self) -> &str {
        "Oracle Cloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://www.oracle.com/cloud/compute/"
    }
    fn credentials_url(&self) -> &str {
        "https://cloud.oracle.com/identity/domains/my-profile/api-keys"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "After the 30-day free trial an Oracle Cloud account can only launch Always Free resources until it is upgraded to Pay As You Go. New tenancies have low compute service limits, and Ampere A1 capacity is often exhausted in popular regions — try another availability domain or shape.",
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
