//! Port of apps/daemon/src/boxes/providers/vm-common.ts
//!
//! Small pieces every VM provider adapter (`vm_providers.rs`) shares: credential checks, the validate wrapper, user data for
//! Linux and Windows, offer grouping by regional price, and the Orquester marker on listed instances.
use super::http::{ProviderHttpError, box_id_from_instance_name, is_auth_error};
use super::price_tables::round_usd;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxKind, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{BoxBootstrap, OkOrMessage, ProviderCallOptions, ProviderCredentials, ProviderInstanceRef};
use rt::abort::AbortSignal;
use rt::{Error, ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cmp::Ordering;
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
    match credentials.get(id).map(|value| rt::str16::trim(value)) {
        Some(value) if !value.is_empty() => Ok(value.to_owned()),
        _ => Err(ProviderInputError::new(provider, format!("{label} is missing")).into()),
    }
}

/// The trimmed value of an optional credential field, or `None`.
pub fn optional_credential(credentials: &ProviderCredentials, id: &str) -> Option<String> {
    credentials.get(id).map(|value| rt::str16::trim(value)).filter(|value| !value.is_empty()).map(str::to_owned)
}

/// Run a cheap authenticated read and turn every failure that is not the caller's abort into `Ok(Err(message))` with the
/// provider's message: wrong keys, missing fields, unreachable APIs, malformed private keys. `check` does its own credential
/// lookup, inside the future.
pub async fn validate_with<T>(options: &ProviderCallOptions, check: impl Future<Output = Result<T>>) -> Result<OkOrMessage> {
    let Err(error) = check.await else { return Ok(Ok(())) };
    options.signal.throw_if_aborted()?;
    if is_auth_error(&error) {
        return Ok(Err(format!("{} (check the key and its permissions)", error.message())));
    }
    Ok(Err(error.message().to_owned()))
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
    rt::base64::encode(text)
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
    let mut groups: IndexMap<String, (Option<f64>, Vec<String>)> = IndexMap::new();
    for (region, price) in prices {
        let rounded = price.map(round_usd);
        let key = rounded.map_or_else(|| "null".to_owned(), rt::num::to_string);
        groups.entry(key).or_insert_with(|| (rounded, Vec::new())).1.push(region.clone());
    }
    let mut sorted: Vec<(Option<f64>, Vec<String>)> = groups.into_values().collect();
    rt::sort::sort_by(&mut sorted, |a, b| by_price(a.0, b.0));
    sorted
        .into_iter()
        .enumerate()
        .map(|(index, (hourly_usd, regions))| BoxSizeOffer {
            id: match regions.first() {
                Some(region) if index > 0 => format!("{size_id}@{region}"),
                _ => size_id.to_owned(),
            },
            label: base.label.clone(),
            vcpu: base.vcpu,
            ram_gb: base.ram_gb,
            disk_gb: base.disk_gb,
            gpu: base.gpu.clone(),
            hourly_usd,
            regions,
        })
        .collect()
}

/// Ascending; an unknown price is last. A `NaN` difference (two unknown prices) counts as equal, as in a JS comparator.
fn by_price(a: Option<f64>, b: Option<f64>) -> Ordering {
    by_number(a.unwrap_or(f64::INFINITY), b.unwrap_or(f64::INFINITY))
}
fn by_number(a: f64, b: f64) -> Ordering {
    (a - b).partial_cmp(&0.0).unwrap_or(Ordering::Equal)
}

/// `cpx11@ash` → `cpx11` (see [`offers_by_regional_price`]).
pub fn base_size_id(size: &str) -> &str {
    size.split_once('@').map_or(size, |(id, _)| id)
}

/// Cheapest first, then by vCPU and RAM, for stable offer lists.
pub fn sort_sizes(mut sizes: Vec<BoxSizeOffer>) -> Vec<BoxSizeOffer> {
    rt::sort::sort_by(&mut sizes, |a, b| {
        by_price(a.hourly_usd, b.hourly_usd)
            .then_with(|| by_number(a.vcpu, b.vcpu))
            .then_with(|| by_number(a.ram_gb, b.ram_gb))
            .then_with(|| rt::intl::locale_compare(&a.id, &b.id))
    });
    sizes
}

/// ISO string or `None` from a provider timestamp (seconds, milliseconds or a date string); a missing field is `None`. A
/// number out of a date's range is JS's `RangeError`.
pub fn iso_or_null<'a>(value: impl Into<Option<&'a Value>>) -> Result<Option<String>> {
    match value.into() {
        Some(Value::Number(number)) => {
            let value = number.as_f64().unwrap_or(f64::NAN);
            if !value.is_finite() {
                return Ok(None);
            }
            rt::date::Date::new(if value < 1e12 { value * 1000.0 } else { value }).to_iso_string().map(Some)
        }
        Some(Value::String(text)) if !text.is_empty() => Ok(rt::date::parse_ms(text).map(rt::date::iso)),
        _ => Ok(None),
    }
}

/// Wait `ms` between two polls of a provider inside a deadline loop (a create operation, a server that must stop before it can be
/// deleted). Fails with the signal's reason as soon as the caller aborts.
pub async fn abortable_delay(ms: i64, signal: &AbortSignal) -> Result<()> {
    signal.throw_if_aborted()?;
    match rt::time::timeout(ms, signal.wait()).await {
        Some(reason) => Err(reason),
        None => Ok(()),
    }
}

/// A required string field of a provider instance ref (persisted `StoredBox::provider_ref`); a number is printed.
pub fn ref_string(provider: &str, ref_: &ProviderInstanceRef, key: &str) -> Result<String> {
    match ref_.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(value.clone()),
        Some(value @ Value::Number(number)) if number.as_f64().is_some_and(f64::is_finite) => Ok(rt::json::string(value)),
        _ => Err(ProviderInputError::new(provider, format!("instance reference has no {key}")).into()),
    }
}

/// An instance ref of the fields that are there (`JSON.stringify` drops an `undefined` one).
pub fn instance_ref<const N: usize>(fields: [(&str, Option<Value>); N]) -> ProviderInstanceRef {
    fields.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect()
}

// Reading a provider's answer. TS only casts it to the documented shape, so an answer of another shape goes on as far as JS does:
// a missing field prints `undefined` and counts as `NaN`, and only reading a field of nothing fails, with JS's `TypeError`.

/// `value.a.b`: `None` is `undefined`; a field of `undefined` or `null` fails.
pub fn read<'v>(value: impl Into<Option<&'v Value>>, path: &[&str]) -> Result<Option<&'v Value>> {
    path.iter().try_fold(value.into(), |value, key| match value {
        None | Some(Value::Null) => Err(unreadable(value, key)),
        Some(value) => Ok(value.get(*key)),
    })
}

/// The array of a `list.filter(…)`: `call` is that expression, for the message of the `TypeError` when it is no array.
pub fn items<'v>(value: Option<&'v Value>, call: &str) -> Result<&'v [Value]> {
    match value {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(uncallable(value, call)),
    }
}

/// The string of a `name.startsWith(…)`: `call` as in [`items`].
pub fn text<'v>(value: Option<&'v Value>, call: &str) -> Result<&'v str> {
    match value {
        Some(Value::String(text)) => Ok(text),
        _ => Err(uncallable(value, call)),
    }
}

/// `items.push(...(value ?? []))`.
pub fn spread(value: Option<&Value>) -> Result<Vec<Value>> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.clone()),
        Some(_) => Err(Error::type_error("Spread syntax requires ...iterable[Symbol.iterator] to be a function")),
    }
}

/// `${value}`.
pub fn shown(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".to_owned(), rt::json::string)
}

/// A field used as a number: `NaN` when missing.
pub fn number(value: Option<&Value>) -> f64 {
    value.map_or(f64::NAN, rt::num::number_value)
}

/// `Number.isFinite(value) ? value : null`.
pub fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|value| value.is_finite())
}

/// A field without its `null` (`value ?? …`).
pub fn present(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

fn unreadable(value: Option<&Value>, key: &str) -> Error {
    let nothing = if value.is_none() { "undefined" } else { "null" };
    Error::type_error(format!("Cannot read properties of {nothing} (reading '{key}')"))
}

fn uncallable(value: Option<&Value>, call: &str) -> Error {
    match present(value) {
        None => unreadable(value, call.rsplit('.').next().unwrap_or(call)),
        Some(_) => Error::type_error(format!("{call} is not a function")),
    }
}

/// `Math.round((mb / 1024) * 10) / 10`: RAM as offers show it.
pub fn mb_to_gb(mb: f64) -> f64 {
    rt::num::round(mb / 1024.0 * 10.0) / 10.0
}
