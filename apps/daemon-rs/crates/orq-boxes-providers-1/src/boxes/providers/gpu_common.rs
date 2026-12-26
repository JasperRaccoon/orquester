//! Port of apps/daemon/src/boxes/providers/gpu-common.ts
//!
//! Small pieces the GPU adapters (`gpu_providers.rs`) share: credential lookup, the validate wrapper, offer labels and number
//! parsing.
use super::http::{ProviderHttpError, ProviderRequest, ProviderResponse};
use orq_api_5::api_pkg::BoxGpuInfo;
use orq_boxes_1::boxes::contracts::{OkOrMessage, ProviderCallOptions, ProviderCredentials};
use rt::abort::AbortSignal;
use rt::{Error, Result};
use serde_json::Value;
use std::future::Future;

/// A required credential field, trimmed; a [`ProviderHttpError`] 401 with a plain message (never the value) when it is missing.
pub fn require_credential(credentials: &ProviderCredentials, field: &str, provider: &str) -> Result<String> {
    todo!()
}

/// Run a cheap authenticated read. Bad credentials (and any other provider failure) become `Ok(Err(message))` with the provider's
/// wording; only the caller's abort fails. `read` does its own credential lookup, inside the future.
pub async fn validate_with<T>(provider: &str, signal: &AbortSignal, read: impl Future<Output = Result<T>>) -> Result<OkOrMessage> {
    todo!()
}

/// [`provider_request`](super::http::provider_request) for providers whose error bodies pair a short code with a sentence
/// (`{"error":"auth_error","msg":"Invalid user key"}`, `{"error":"unauthorized","message":"…"}`): the generic helper would show the
/// code, this shows the sentence.
pub async fn provider_request_worded(provider: &str, request: ProviderRequest, options: &ProviderCallOptions) -> Result<ProviderResponse> {
    todo!()
}

/// [`ProviderHttpError`] with a 404: the instance (or resource) no longer exists.
pub fn is_not_found(error: &Error) -> bool {
    error.downcast_ref::<ProviderHttpError>().is_some_and(|error| error.status == 404)
}

/// A finite number from a provider field that may be a number, a numeric string, or missing: `num(data.get("x"))`, `num(&data["x"])`.
pub fn num<'a>(value: impl Into<Option<&'a Value>>) -> Option<f64> {
    todo!()
}

/// A provider field's non-empty string.
pub fn str<'a>(value: impl Into<Option<&'a Value>>) -> Option<&'a str> {
    value.into().and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// Hourly USD rounded to a tenth of a cent, or `None` for missing/zero/negative prices.
pub fn hourly(value: Option<f64>) -> Option<f64> {
    todo!()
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
    todo!()
}

/// ISO string from an epoch-seconds number, an ISO/date string, or `None`.
pub fn iso_time<'a>(value: impl Into<Option<&'a Value>>) -> Option<String> {
    todo!()
}

/// Poll `read` with a growing interval (1 s → 10 s) until it returns a value or `deadline_ms` passes (then `None`). For provider
/// states that only polling can observe; the caller's signal aborts it.
pub async fn poll_until<T>(read: impl AsyncFnMut() -> Result<Option<T>>, signal: &AbortSignal, deadline_ms: i64) -> Result<Option<T>> {
    todo!()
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
    todo!()
}

/// Fails with the signal's reason when aborted (between multi-call steps).
pub fn throw_if_aborted(signal: &AbortSignal) -> Result<()> {
    signal.throw_if_aborted()
}
