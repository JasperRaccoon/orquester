//! Port of apps/daemon/src/boxes/providers/vultr.ts
//!
//! Vultr (https://www.vultr.com/api/). Linux and Windows boxes.
//!
//! - Auth: an account API key as a bearer token. Vultr checks the caller's IP
//!   against the key's access-control list.
//! - Prices: `/plans` carries live hourly prices; the Windows licence fee is
//!   not in the API and comes from price-tables.ts.
//! - Marker: tags `orquester-box` (the list filter) and `orquester-box=<boxId>`;
//!   the label is the instance name.
//! - Bootstrap: Linux gets cloud-init `user_data`. Windows images run a Vultr
//!   "boot" startup script once at first boot (`C:\image\firstboot.cmd`, as
//!   Administrator); the script created for the box is a cmd/PowerShell
//!   polyglot that runs `powershell_script`, and is deleted with the box.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxProviderCredentialField, BoxProviderId};
use orq_boxes_1::boxes::contracts::{
    BoxBootstrap, BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials,
    ProviderInstanceRef, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const PROVIDER: &str = "Vultr";
const API: &str = "https://api.vultr.com/v2";
/// The Windows boot script: cmd runs PowerShell, which reads this same file and runs everything after the marker line, so the
/// PowerShell script needs no cmd escaping and has no command-line length limit. The marker is split in the command so only the real
/// marker line matches.
pub fn vultr_windows_boot_script(bootstrap: &BoxBootstrap) -> String {
    todo!()
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![BoxProviderCredentialField {
        id: "apiKey".into(),
        label: "API key".into(),
        secret: true,
        placeholder: None,
        help: Some(
            "Account → API: enable the API and copy the key. Under Access Control, allow this Orquester host's IP address (or any IPv4/IPv6).".into(),
        ),
        optional: None,
    }]
});

/// Vultr: [`vultr_adapter`].
struct VultrAdapter;

/// TS `vultrAdapter`. It holds no state.
pub fn vultr_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(VultrAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for VultrAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Vultr
    }
    fn label(&self) -> &str {
        "Vultr"
    }
    fn kinds(&self) -> &[BoxKind] {
        &[BoxKind::Linux, BoxKind::Windows]
    }
    fn website(&self) -> &str {
        "https://www.vultr.com"
    }
    fn credentials_url(&self) -> &str {
        "https://my.vultr.com/settings/#settingsapi"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some("The API key's access control list must allow this Orquester host's public IP.")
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
