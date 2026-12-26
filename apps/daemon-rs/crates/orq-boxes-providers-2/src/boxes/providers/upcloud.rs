//! Port of apps/daemon/src/boxes/providers/upcloud.ts
//!
//! UpCloud (https://developers.upcloud.com/1.3/). Linux boxes only.
//!
//! - Auth: an API token (`ucat_…`) as a bearer token, or the username and
//!   password of an API subaccount (HTTP Basic; UpCloud discourages it and
//!   needs API access enabled for that account).
//! - Prices: `/1.3/price` lists per-zone hourly prices in cents of the account
//!   currency (EUR or USD); `server_plan_<plan>` covers CPU, RAM, the plan's
//!   storage and one public IPv4. Cloud Native plans include no storage, so the
//!   root disk Orquester gives them is added at the `storage_maxiops` rate.
//! - Marker: the `orquester-box=<boxId>` label (`?label=orquester-box` lists
//!   them); title and hostname are `orq-<boxId>`.
//! - Bootstrap: cloud-init `user_data` with the metadata service on, which
//!   UpCloud's cloud-init templates require (as they require an SSH key — the
//!   request's throwaway public key).
//! - Windows is not offered: UpCloud ignores `user_data` and `login_user` on
//!   non-Linux templates and runs no first-boot script on its Windows
//!   templates, and custom Windows images need UpCloud's approval, so there is
//!   no unattended way to start `orq-agent` there.
//! - Destroy: a server must be stopped before it can be deleted; destroy hard
//!   stops it, polls until it is stopped (with a deadline), then deletes it
//!   together with its storage (`storages=1&backups=delete`).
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

const PROVIDER: &str = "UpCloud";
const KINDS: &[BoxKind] = &[BoxKind::Linux];

/// How long the adapter polls ([`UPCLOUD_TIMING`]).
#[derive(Debug)]
pub struct UpcloudTiming {
    pub poll_ms: Cell<i64>,
    pub destroy_deadline_ms: Cell<i64>,
}
thread_local! {
    /// TS `upcloudTiming`: tests set it (`UPCLOUD_TIMING.with(|timing| timing.poll_ms.set(0))`), each for its own thread.
    pub static UPCLOUD_TIMING: UpcloudTiming =
        const { UpcloudTiming { poll_ms: Cell::new(3_000), destroy_deadline_ms: Cell::new(300_000) } };
}

static CREDENTIAL_FIELDS: LazyLock<Vec<BoxProviderCredentialField>> = LazyLock::new(|| {
    vec![
        BoxProviderCredentialField {
            id: "token".into(),
            label: "API token".into(),
            secret: true,
            placeholder: Some("ucat_…".into()),
            help: Some(
                "In the UpCloud Control Panel open Account → API Tokens and create a token (shown once). Or leave this empty and enter an API subaccount's username and password."
                    .into(),
            ),
            optional: Some(true),
        },
        BoxProviderCredentialField {
            id: "username".into(),
            label: "Username".into(),
            secret: false,
            placeholder: None,
            help: Some(
                "Only without a token: an API subaccount (People page) with API access enabled."
                    .into(),
            ),
            optional: Some(true),
        },
        BoxProviderCredentialField {
            id: "password".into(),
            label: "Password".into(),
            secret: true,
            placeholder: None,
            help: Some(
                "Only without a token: the subaccount's password."
                    .into(),
            ),
            optional: Some(true),
        },
    ]
});

/// [`upcloud_adapter`].
struct UpcloudAdapter;

/// TS `upcloudAdapter`. It holds no state.
pub fn upcloud_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(UpcloudAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for UpcloudAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Upcloud
    }
    fn label(&self) -> &str {
        "UpCloud"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        "https://upcloud.com"
    }
    fn credentials_url(&self) -> &str {
        "https://hub.upcloud.com/account/api-tokens"
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &CREDENTIAL_FIELDS
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "UpCloud API tokens expire (365 days at most); save a new token here when the old one runs out.",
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
