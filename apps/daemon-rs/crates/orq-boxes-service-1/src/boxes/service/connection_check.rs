//! Port of apps/daemon/src/boxes/service/connection-check.ts
//!
//! The connection Check's words: why a box could not reach `<url>` (fetch's "fetch failed" says nothing; its `cause` chain carries the
//! socket, DNS or TLS error), and what to do about it.
use orq_api_5::api_pkg::{BoxConnectionMode, BoxLocalTailscale};
use rt::Error;

rt::string_enum! {
    pub enum CheckFailureKind { Dns = "dns", Refused = "refused", Timeout = "timeout", Certificate = "certificate", Reset = "reset", Other = "other" }
}

const CERTIFICATE_CODES: &[&str] = &[
    "ERR_TLS_CERT_ALTNAME_INVALID",
    "CERT_HAS_EXPIRED",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "SELF_SIGNED_CERT_IN_CHAIN",
    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
    "CERT_NOT_YET_VALID",
];
const TIMEOUT_CODES: &[&str] = &["ETIMEDOUT", "EHOSTUNREACH", "ENETUNREACH", "UND_ERR_CONNECT_TIMEOUT", "UND_ERR_HEADERS_TIMEOUT", "ABORT_ERR"];

/// What [`classify_fetch_error`] makes of a failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassifiedFetchError {
    pub kind: CheckFailureKind,
    pub detail: String,
}

/// What went wrong under a failed fetch, from the codes, names and messages of its causes (and of an `AggregateError`'s `errors` prop).
pub fn classify_fetch_error(error: &Error) -> ClassifiedFetchError {
    todo!()
}

/// What a remedy depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckContext {
    pub mode: BoxConnectionMode,
    /// Tailscale on this machine, when known.
    pub local: Option<BoxLocalTailscale>,
    /// The daemon's local HTTP port, when known (the reverse proxy remedy names it).
    pub daemon_port: Option<u16>,
}

/// What to do next, or `None` when there is nothing specific to say. `kind` `None` is TS's `"status"`: something answered, but not
/// Orquester.
pub fn check_remedy(url: &str, kind: Option<CheckFailureKind>, context: &CheckContext) -> Option<String> {
    todo!()
}

/// The Check's message for a fetch that threw.
pub fn fetch_failure_message(url: &str, error: &Error, context: &CheckContext) -> String {
    todo!()
}

/// The Check's message for an answer other than Orquester's 401.
pub fn status_failure_message(url: &str, status: u16, context: &CheckContext) -> String {
    todo!()
}
