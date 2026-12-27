//! Port of apps/daemon/src/boxes/providers/gpu-common.ts
//!
//! Small pieces the GPU adapters (`gpu_providers.rs`) share: credential lookup, the validate wrapper, offer labels and number
//! parsing.
use super::http::{ProviderHttpError, ProviderRequest, ProviderResponse, abortable_delay, is_auth_error, provider_request};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxGpuInfo, BoxPriceSource, BoxSizeOffer};
use orq_boxes_1::boxes::contracts::{
    OkOrMessage, ProviderCallOptions, ProviderCredentials, ProviderInstanceState, ProviderInstanceStatus, ProviderOffers,
};
use rt::abort::AbortSignal;
use rt::{Error, Result, json, str16};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::future::Future;

/// A required credential field, trimmed; a [`ProviderHttpError`] 401 with a plain message (never the value) when it is missing.
pub fn require_credential(credentials: &ProviderCredentials, field: &str, provider: &str) -> Result<String> {
    match credentials.get(field).map(|value| str16::trim(value)) {
        Some(value) if !value.is_empty() => Ok(value.to_owned()),
        _ => Err(ProviderHttpError::new(provider, 401, format!("{provider}: the {field} credential is not set"), Value::Null).into()),
    }
}

/// Run a cheap authenticated read. Bad credentials (and any other provider failure) become `Ok(Err(message))` with the provider's
/// wording; only the caller's abort fails. `read` does its own credential lookup, inside the future.
pub async fn validate_with<T>(provider: &str, signal: &AbortSignal, read: impl Future<Output = Result<T>>) -> Result<OkOrMessage> {
    let Err(error) = read.await else { return Ok(Ok(())) };
    signal.throw_if_aborted()?;
    if is_auth_error(&error) {
        return Ok(Err(format!("{provider} rejected the API key: {}", str16::replace(error.message(), &format!("{provider}: "), ""))));
    }
    Ok(Err(json::non_empty(Some(error.message())).map_or_else(|| format!("{provider}: validation failed"), str::to_owned)))
}

/// [`provider_request`](super::http::provider_request) for providers whose error bodies pair a short code with a sentence
/// (`{"error":"auth_error","msg":"Invalid user key"}`, `{"error":"unauthorized","message":"…"}`): the generic helper would show the
/// code, this shows the sentence.
pub async fn provider_request_worded(provider: &str, request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    let error = match provider_request(provider, request, options).await {
        Ok(response) => return Ok(response),
        Err(error) => error,
    };
    if let Some(failure) = error.downcast_ref::<ProviderHttpError>() {
        let sentence = ["msg", "message"].into_iter().filter_map(|key| json::get_str(&failure.body, &[key])).map(str16::trim).find(|text| !text.is_empty());
        let coded = json::get_str(&failure.body, &["error"]).is_some_and(|code| !rt::re!(r"\s").test(code));
        if let Some(sentence) = sentence.filter(|_| coded) {
            let message = format!("{provider}: {}", str16::slice(sentence, 0, 300));
            return Err(ProviderHttpError::new(provider, failure.status, message, failure.body.clone()).into());
        }
    }
    Err(error)
}

/// [`ProviderHttpError`] with a 404: the instance (or resource) no longer exists.
pub fn is_not_found(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 404)
}

/// A finite number from a provider field that may be a number, a numeric string, or missing: `num(data.get("x"))`, `num(&data["x"])`.
pub fn num<'a>(value: impl Into<Option<&'a Value>>) -> Option<f64> {
    match value.into()? {
        Value::Number(number) => number.as_f64().filter(|number| number.is_finite()),
        Value::String(text) if !str16::trim(text).is_empty() => Some(rt::num::number(text)).filter(|number| number.is_finite()),
        _ => None,
    }
}

/// A provider field's non-empty string.
pub fn str<'a>(value: impl Into<Option<&'a Value>>) -> Option<&'a str> {
    value.into().and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// Hourly USD rounded to a tenth of a cent, or `None` for missing/zero/negative prices.
pub fn hourly(value: Option<f64>) -> Option<f64> {
    let value = value.filter(|value| value.is_finite() && *value > 0.0)?;
    Some(rt::num::round(value * 1000.0) / 1000.0)
}

/// What [`gpu_size_label`] adds after the GPU; zero and empty are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuSizeLabelExtras {
    pub vcpu: Option<f64>,
    pub ram_gb: Option<f64>,
    pub note: Option<String>,
}

/// "1× RTX 4090 24 GB · 16 vCPU · 64 GB RAM": the size label the offers list shows.
pub fn gpu_size_label(gpu: &BoxGpuInfo, extras: GpuSizeLabelExtras) -> String {
    let some = |value: Option<f64>| value.filter(|value| *value != 0.0).map(rt::num::to_string);
    let vram = some(gpu.vram_gb).map(|vram| format!(" {vram} GB")).unwrap_or_default();
    let mut parts = vec![format!("{}× {}{vram}", gpu.count, gpu.model)];
    if let Some(vcpu) = some(extras.vcpu) {
        parts.push(format!("{vcpu} vCPU"));
    }
    if let Some(ram_gb) = some(extras.ram_gb) {
        parts.push(format!("{ram_gb} GB RAM"));
    }
    if let Some(note) = extras.note.filter(|note| !note.is_empty()) {
        parts.push(note);
    }
    parts.join(" · ")
}

/// [`checked_iso_time`] for a field that is a date string, which never fails.
pub fn iso_time<'a>(value: impl Into<Option<&'a Value>>) -> Option<String> {
    checked_iso_time(value).ok().flatten()
}

/// TS `isoTime`: ISO string from an epoch-seconds number, an ISO/date string, or `None`. A number out of a date's range is JS's
/// `RangeError`.
pub fn checked_iso_time<'a>(value: impl Into<Option<&'a Value>>) -> Result<Option<String>> {
    match value.into() {
        Some(Value::Number(number)) => {
            let Some(value) = number.as_f64().filter(|value| value.is_finite() && *value > 0.0) else { return Ok(None) };
            // Epoch seconds (providers here never send ms below year 2001 in seconds form).
            rt::date::Date::new(if value < 1e12 { value * 1000.0 } else { value }).to_iso_string().map(Some)
        }
        Some(Value::String(text)) if !text.is_empty() => Ok(rt::date::parse_ms(text).map(rt::date::iso)),
        _ => Ok(None),
    }
}

/// Poll `read` with a growing interval (1 s → 10 s) until it returns a value or `deadline_ms` passes (then `None`). For provider
/// states that only polling can observe; the caller's signal aborts it.
pub async fn poll_until<T>(mut read: impl AsyncFnMut() -> Result<Option<T>>, signal: &AbortSignal, deadline_ms: i64) -> Result<Option<T>> {
    let deadline = rt::time::now_ms() + deadline_ms;
    let mut attempt: u32 = 0;
    loop {
        if let Some(value) = read().await? {
            return Ok(Some(value));
        }
        let wait = 1000_i64.saturating_mul(2_i64.saturating_pow(attempt)).min(10_000);
        if rt::time::now_ms() + wait > deadline {
            return Ok(None);
        }
        abortable_delay(wait, signal).await?;
        attempt = attempt.saturating_add(1);
    }
}

/// `posix_script` that deletes its own file before it does anything else: a bootstrap written to a file (it embeds the single-use
/// token) leaves no copy behind once `sh` has opened it, whether it succeeds or not. Run it as `sh <file>` (`$0` is the file).
pub fn self_deleting_script(posix_script: &str) -> String {
    format!("rm -f \"$0\"\n{posix_script}")
}

/// The bootstrap as one shell command line, for providers whose "startup command" is a single string (templated into cloud-init or
/// run by their agent): decode the base64 bootstrap into a private temp file (mktemp → 0600) and start it detached, so the command
/// returns at once and the script survives the provider's shell. Base64 keeps the line free of quotes and newlines.
///
/// The line itself (the token inside its base64) is in the argv of the shell that runs it, so only that shell may see it, briefly:
/// the braces background `nohup sh "$f"` alone (a fork that execs it), never the whole `&&` list, which would leave a subshell
/// carrying this argv as the parent of the bootstrap, and of `orq-agent`, for the box's lifetime. The script deletes its file first
/// ([`self_deleting_script`]).
pub fn detached_start_command(posix_script: &str) -> String {
    let encoded = rt::base64::encode(self_deleting_script(posix_script));
    format!(r#"f=$(mktemp) && echo {encoded} | base64 -d > "$f" && {{ nohup sh "$f" > "$f.log" 2>&1 & }}"#)
}

/// Fails with the signal's reason when aborted (between multi-call steps).
pub fn throw_if_aborted(signal: &AbortSignal) -> Result<()> {
    signal.throw_if_aborted()
}

// How the adapters read an answer TS only casts.

/// `value ?? undefined`: a `null` counts as missing.
pub fn present<'a>(value: impl Into<Option<&'a Value>>) -> Option<&'a Value> {
    value.into().filter(|value| !value.is_null())
}

/// `value ?? []`. Anything else that is no array fails, as walking it does in TS: it is not an empty answer.
pub fn list<'a>(value: impl Into<Option<&'a Value>>, what: &str) -> Result<&'a [Value]> {
    match present(value) {
        None => Ok(&[]),
        Some(Value::Array(list)) => Ok(list),
        Some(_) => Err(Error::type_error(format!("{what} is not iterable"))),
    }
}

/// `Object.entries(value ?? {})`.
pub fn entries<'a>(value: impl Into<Option<&'a Value>>) -> Vec<(String, &'a Value)> {
    match value.into() {
        Some(Value::Object(map)) => map.iter().map(|(key, value)| (key.clone(), value)).collect(),
        Some(Value::Array(list)) => list.iter().enumerate().map(|(index, value)| (index.to_string(), value)).collect(),
        _ => vec![],
    }
}

/// A field TS holds as a `string`, as `${value}` prints it.
pub fn text<'a>(value: impl Into<Option<&'a Value>>) -> String {
    value.into().map_or_else(|| "undefined".to_owned(), json::string)
}

/// `value ?? null` for a `string` field.
pub fn text_or_null<'a>(value: impl Into<Option<&'a Value>>) -> Option<String> {
    present(value).map(json::string)
}

/// An object literal: a member that is `undefined` (`None`) is left out, as serialising it does.
pub fn object<const N: usize>(members: [(&str, Option<Value>); N]) -> Map<String, Value> {
    members.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect()
}

/// `sizes.sort(…)`: cheapest first, unpriced last.
pub fn sort_by_price(sizes: &mut Vec<BoxSizeOffer>) {
    rt::sort::sort_by(sizes, |a, b| {
        let price = |size: &BoxSizeOffer| size.hourly_usd.unwrap_or(f64::INFINITY);
        price(a).partial_cmp(&price(b)).unwrap_or(Ordering::Equal)
    });
}

/// What an adapter answers for a kind it does not rent.
pub fn no_offers() -> ProviderOffers {
    ProviderOffers { sizes: vec![], regions: vec![], images: vec![], price_source: BoxPriceSource::Live }
}

/// The status of an instance the provider no longer knows.
pub fn gone(detail: &str) -> ProviderInstanceStatus {
    ProviderInstanceStatus { state: ProviderInstanceState::Gone, detail: Some(detail.to_owned()), public_ip: None, hourly_usd: None }
}

/// `{ Authorization: "Bearer <apiKey>" }`.
pub fn bearer(credentials: &ProviderCredentials, provider: &str) -> Result<IndexMap<String, String>> {
    Ok(IndexMap::from([("Authorization".to_owned(), format!("Bearer {}", require_credential(credentials, "apiKey", provider)?))]))
}

#[cfg(test)]
#[path = "gpu_common_test.rs"]
mod gpu_common_test;
