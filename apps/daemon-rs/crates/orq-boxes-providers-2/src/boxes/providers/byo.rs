//! Port of apps/daemon/src/boxes/providers/byo.ts
//!
//! Bring-your-own machines (Devices phase 3 §2.1): the owner's own always-on Mac, Linux or Windows
//! machine, paired once with a one-line command or over SSH (`service/byo.ts`). Nothing is rented, so this adapter makes
//! no call anywhere: it costs nothing, has no credentials and no deadline, lists no managed
//! instances (the reconciler never sweeps or destroys a machine), and `create` refuses — a machine
//! is paired, never created. Its offers are the machines themselves (`byo_offers`), built by
//! the box settings from the records: one "size" per idle, connected machine of the kind.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxKind, BoxPriceSource, BoxProviderCredentialField, BoxProviderId, BoxRegionOffer, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, OkOrMessage, ProviderCallOptions, ProviderCreateRequest, ProviderCreateResult, ProviderCredentials, ProviderInstanceRef,
    ProviderInstanceState, ProviderInstanceStatus, ProviderManagedInstance, ProviderOffers,
};
use orq_config_3::config_pkg::StoredBox;
use rt::Result;
use std::rc::Rc;
use std::sync::LazyLock;

const KINDS: &[BoxKind] = &[BoxKind::Linux, BoxKind::Macos, BoxKind::Windows];

/// The one "region" of every machine.
pub static BYO_REGION: LazyLock<BoxRegionOffer> =
    LazyLock::new(|| BoxRegionOffer { id: "own".into(), label: "Your machine".into(), country: None });

fn offers_of(sizes: Vec<BoxSizeOffer>) -> ProviderOffers {
    ProviderOffers { sizes, regions: vec![BYO_REGION.clone()], images: Vec::new(), price_source: BoxPriceSource::Table }
}

/// [`byo_adapter`].
struct ByoAdapter;

/// TS `byoAdapter`. It holds no state.
pub fn byo_adapter() -> Rc<dyn BoxProviderAdapter> {
    Rc::new(ByoAdapter)
}

#[async_trait(?Send)]
impl BoxProviderAdapter for ByoAdapter {
    fn id(&self) -> BoxProviderId {
        BoxProviderId::Byo
    }
    fn label(&self) -> &str {
        "Your machines"
    }
    fn kinds(&self) -> &[BoxKind] {
        KINDS
    }
    fn website(&self) -> &str {
        ""
    }
    fn credentials_url(&self) -> &str {
        ""
    }
    fn credential_fields(&self) -> &[BoxProviderCredentialField] {
        &[]
    }
    fn account_note(&self) -> Option<&str> {
        Some(
            "Your own always-on Mac, Linux or Windows machine, paired with a one-line command. Free; Orquester never deletes it.",
        )
    }
    fn max_lifetime_minutes(&self) -> Option<i64> {
        None
    }

    async fn validate(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<OkOrMessage> {
        Ok(Ok(()))
    }

    async fn offers(&self, credentials: &ProviderCredentials, kind: BoxKind, options: &ProviderCallOptions) -> Result<ProviderOffers> {
        Ok(offers_of(Vec::new()))
    }

    async fn create(
        &self,
        credentials: &ProviderCredentials,
        request: &ProviderCreateRequest,
        options: &ProviderCallOptions,
    ) -> Result<ProviderCreateResult> {
        Err(rt::Error::new(
            "Bring-your-own machines are paired (Settings → Plugins → Ephemeral AI VMs → Add your machine), not created.",
        ))
    }

    async fn status(
        &self,
        credentials: &ProviderCredentials,
        ref_: &ProviderInstanceRef,
        options: &ProviderCallOptions,
    ) -> Result<ProviderInstanceStatus> {
        // Never reached (no credentials, so the reconciler asks nothing): a machine is there while it is paired.
        Ok(ProviderInstanceStatus { state: ProviderInstanceState::Running, detail: None, public_ip: None, hourly_usd: Some(0.0) })
    }

    async fn destroy(&self, credentials: &ProviderCredentials, ref_: &ProviderInstanceRef, options: &ProviderCallOptions) -> Result<()> {
        Ok(())
    }

    async fn list_managed(&self, credentials: &ProviderCredentials, options: &ProviderCallOptions) -> Result<Vec<ProviderManagedInstance>> {
        Ok(Vec::new())
    }
}

/// A paired machine nobody uses that is connected now: a project or a chat may take it. A machine marked "Use for device
/// simulators" never is: the device service owns it (its hub, simulators and the owner's account), so a chat or project must not run
/// commands there.
pub fn byo_machine_idle(record: &StoredBox, connected: bool) -> bool {
    record.provider == "byo" && record.purpose == "machine" && record.device_host != Some(true) && record.state == "ready" && connected
}

/// "Mac mini (macOS, arm64)".
pub fn byo_machine_label(record: &StoredBox) -> String {
    let name = record.machine_name.as_ref().unwrap_or(&record.name);
    let os = match record.os.as_ref().and_then(Option::as_deref) {
        Some("darwin") => Some("macOS"),
        Some("linux") => Some("Linux"),
        Some("win32") => Some("Windows"),
        _ => None,
    };
    let arch = record.arch.as_ref().and_then(Option::as_deref).filter(|arch| !arch.is_empty());
    let details: Vec<&str> = [os, arch].into_iter().flatten().collect();
    if details.is_empty() { name.clone() } else { format!("{name} ({})", details.join(", ")) }
}

/// The machines a project or a chat may use for `kind`, as offers: one size per idle, connected machine (price 0), in the one
/// [`BYO_REGION`]. Machines marked as device hosts are never offered ([`byo_machine_idle`]). `connected`: whether a box id is.
pub fn byo_offers<'a>(records: impl IntoIterator<Item = &'a StoredBox>, kind: BoxKind, connected: impl Fn(&str) -> bool) -> ProviderOffers {
    let mut machines: Vec<&StoredBox> =
        records.into_iter().filter(|record| record.kind == kind.as_str() && byo_machine_idle(record, connected(&record.id))).collect();
    rt::sort::sort_by(&mut machines, |a, b| rt::intl::locale_compare(&a.created_at, &b.created_at));
    let size = |record: &StoredBox| BoxSizeOffer {
        id: record.id.clone(),
        label: byo_machine_label(record),
        vcpu: 0.0,
        ram_gb: 0.0,
        disk_gb: None,
        gpu: None,
        hourly_usd: Some(0.0),
        regions: Vec::new(),
    };
    offers_of(machines.into_iter().map(size).collect())
}

#[cfg(test)]
#[path = "byo_test.rs"]
mod byo_test;
