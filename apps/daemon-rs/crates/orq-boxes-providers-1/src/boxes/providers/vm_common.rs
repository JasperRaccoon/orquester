//! Port of apps/daemon/src/boxes/providers/vm-common.ts
//!
//! Small pieces every VM provider adapter (`vm_providers.rs`) shares: credential checks, the validate wrapper, user data for
//! Linux and Windows, offer grouping by regional price, and the Orquester marker on listed instances.
use super::http::{ProviderHttpError, box_id_from_instance_name};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxKind, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{BoxBootstrap, OkOrMessage, ProviderCallOptions, ProviderCredentials, ProviderInstanceRef};
use rt::abort::AbortSignal;
use rt::{Error, ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::future::Future;

/// The tag/label key every Orquester instance carries (value: the box id).
pub const BOX_TAG_KEY: &str = "orquester-box";

/// A credential field the owner left empty, or a request the adapter cannot serve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderInputError {
    pub provider: String,
    /// `<provider>: <message>`.
    pub message: String,
}
impl ProviderInputError {
    /// `new ProviderInputError(provider, message)`: the provider is put before the message.
    pub fn new(provider: &str, message: impl AsRef<str>) -> Self {
        Self { provider: provider.to_owned(), message: format!("{provider}: {}", message.as_ref()) }
    }
}
impl ErrorClass for ProviderInputError {
    fn name(&self) -> Cow<'static, str> {
        "ProviderInputError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("provider".to_owned(), self.provider.as_str().into())])
    }
}

/// The trimmed value of a required credential field; [`ProviderInputError`] when empty.
pub fn require_credential(provider: &str, credentials: &ProviderCredentials, id: &str, label: &str) -> Result<String> {
    todo!()
}

/// The trimmed value of an optional credential field, or `None`.
pub fn optional_credential(credentials: &ProviderCredentials, id: &str) -> Option<String> {
    todo!()
}

/// Run a cheap authenticated read and turn every failure that is not the caller's abort into `Ok(Err(message))` with the
/// provider's message: wrong keys, missing fields, unreachable APIs, malformed private keys. `check` does its own credential
/// lookup, inside the future.
pub async fn validate_with<T>(options: &ProviderCallOptions, check: impl Future<Output = Result<T>>) -> Result<OkOrMessage> {
    todo!()
}

/// [`ProviderHttpError`] with a 404.
pub fn is_not_found(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 404)
}

/// [`ProviderInputError`] for a kind outside `kinds`.
pub fn assert_kind(provider: &str, kinds: &[BoxKind], kind: BoxKind) -> Result<()> {
    if kinds.contains(&kind) { Ok(()) } else { Err(ProviderInputError::new(provider, format!("does not rent {kind} boxes")).into()) }
}

pub fn is_windows_kind(kind: BoxKind) -> bool {
    matches!(kind, BoxKind::Windows | BoxKind::WindowsGpu)
}

pub fn is_gpu_kind(kind: BoxKind) -> bool {
    matches!(kind, BoxKind::LinuxGpu | BoxKind::WindowsGpu)
}

/// Windows user data for cloudbase-init (and OCI/Exoscale/OVH/Scaleway images that run it): `#ps1_sysnative` runs the script with
/// the 64-bit PowerShell as LocalSystem on first boot.
pub fn cloudbase_init_user_data(bootstrap: &BoxBootstrap) -> String {
    format!("#ps1_sysnative\r\n{}", bootstrap.powershell_script)
}

/// Linux: cloud-init user data; Windows: cloudbase-init PowerShell user data.
pub fn user_data_for(kind: BoxKind, bootstrap: &BoxBootstrap) -> String {
    if is_windows_kind(kind) { cloudbase_init_user_data(bootstrap) } else { bootstrap.cloud_init.clone() }
}

/// The base64 of a text's UTF-8.
pub fn base64(text: &str) -> String {
    todo!()
}

/// The box id an instance belongs to: the tag value when present, else parsed from `orq-<boxId>`.
pub fn managed_box_id(tag_value: Option<&str>, name: &str) -> Option<String> {
    match tag_value {
        Some(tag) if !tag.is_empty() => Some(tag.to_owned()),
        _ => box_id_from_instance_name(name),
    }
}

/// Whether an instance's name is Orquester's marker (`orq-<boxId>`).
pub fn is_managed_name(name: &str) -> bool {
    box_id_from_instance_name(name).is_some()
}

/// What every offer of one size shares ([`offers_by_regional_price`]): a [`BoxSizeOffer`] without id, price and regions.
#[derive(Clone, Debug, PartialEq)]
pub struct RegionalSizeBase {
    pub label: String,
    pub vcpu: f64,
    pub ram_gb: f64,
    pub disk_gb: Option<f64>,
    pub gpu: Option<BoxGpuInfo>,
}

/// Sizes whose price differs by region become one offer per price, so the price the UI shows is the price of the region picked.
/// The cheapest group keeps the plain size id; other groups get `<size>@<first region>`, which [`base_size_id`] strips again
/// before calling the provider. `prices`: region → hourly USD, `None` when unknown.
pub fn offers_by_regional_price(base: &RegionalSizeBase, size_id: &str, prices: &IndexMap<String, Option<f64>>) -> Vec<BoxSizeOffer> {
    todo!()
}

/// `cpx11@ash` → `cpx11` (see [`offers_by_regional_price`]).
pub fn base_size_id(size: &str) -> &str {
    size.split_once('@').map_or(size, |(id, _)| id)
}

/// Cheapest first, then by vCPU and RAM, for stable offer lists.
pub fn sort_sizes(sizes: Vec<BoxSizeOffer>) -> Vec<BoxSizeOffer> {
    todo!()
}

/// ISO string or `None` from a provider timestamp (seconds, milliseconds or a date string); a missing field is `None`.
pub fn iso_or_null<'a>(value: impl Into<Option<&'a Value>>) -> Option<String> {
    todo!()
}

/// Wait `ms` between two polls of a provider inside a deadline loop (a create operation, a server that must stop before it can be
/// deleted). Fails with the signal's reason as soon as the caller aborts.
pub async fn abortable_delay(ms: i64, signal: &AbortSignal) -> Result<()> {
    todo!()
}

/// A required string field of a provider instance ref (persisted `StoredBox::provider_ref`); a number is printed.
pub fn ref_string(provider: &str, ref_: &ProviderInstanceRef, key: &str) -> Result<String> {
    todo!()
}
