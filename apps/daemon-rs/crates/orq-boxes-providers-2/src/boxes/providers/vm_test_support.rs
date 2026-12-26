//! What the VM provider tests share: building replay routes and reading results the way the TS assertions do.
pub use super::super::fixtures::vm_replay::{Replay, ReplayRoute, TEST_BOX_ID, fixture, replay_fetch, replay_options, test_bootstrap, test_create_request};
pub use orq_api_5::api_pkg::{BoxKind, BoxProviderId};
pub use orq_boxes_1::boxes::contracts::{
    BoxProviderAdapter, ProviderCallOptions, ProviderCreateRequest, ProviderInstanceRef, ProviderInstanceState, ProviderInstanceStatus, ProviderOffers,
};
use orq_boxes_1::boxes::contracts::{OkOrMessage, ProviderCredentials};
use orq_boxes_providers_1::boxes::providers::http::ProviderHttpError;
use rt::json::{deep_equal, to_value};
use serde::Serialize;
pub use serde_json::{Value, json};

pub fn credentials(fields: &[(&str, &str)]) -> ProviderCredentials {
    fields.iter().map(|(id, value)| ((*id).to_owned(), (*value).to_owned())).collect()
}

/// An instance ref from its JSON.
pub fn reference(fields: Value) -> ProviderInstanceRef {
    fields.as_object().unwrap().clone()
}

/// A route answering 200.
pub fn route(method: &str, url: impl AsRef<str>, body: Value) -> ReplayRoute {
    ReplayRoute { method: method.into(), url: url.as_ref().into(), body: Some(body), ..Default::default() }
}
pub fn get(url: impl AsRef<str>, body: Value) -> ReplayRoute {
    route("GET", url, body)
}
pub fn post(url: impl AsRef<str>, body: Value) -> ReplayRoute {
    route("POST", url, body)
}
/// A route with an empty answer.
pub fn empty(method: &str, url: impl AsRef<str>, status: u16) -> ReplayRoute {
    ReplayRoute { body: None, ..route(method, url, Value::Null) }.status(status)
}

impl ReplayRoute {
    pub fn status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
    pub fn times(mut self, times: f64) -> Self {
        self.times = Some(times);
        self
    }
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.insert(name.into(), value.into());
        self
    }
}

/// `{ ...value, [path]: field }`, at any depth.
pub fn with(value: &Value, path: &[&str], field: impl Into<Value>) -> Value {
    let mut changed = value.clone();
    let mut at = &mut changed;
    for key in path {
        at = &mut at[*key];
    }
    *at = field.into();
    changed
}

/// `assert.deepEqual(actual, expected)` on the wire form.
#[track_caller]
pub fn assert_same(actual: impl Serialize, expected: Value) {
    let actual = to_value(&actual);
    assert!(deep_equal(&actual, &expected), "\n  actual: {}\nexpected: {}", rt::json::stringify(&actual), rt::json::stringify(&expected));
}

/// `validate`'s message; fails when it said ok.
#[track_caller]
pub fn refusal(answer: rt::Result<OkOrMessage>) -> String {
    answer.unwrap().unwrap_err()
}

/// The [`ProviderHttpError`] a call failed with.
#[track_caller]
pub fn http_error<T: std::fmt::Debug>(result: rt::Result<T>) -> ProviderHttpError {
    let error = result.unwrap_err();
    error.downcast_ref::<ProviderHttpError>().unwrap_or_else(|| panic!("not a ProviderHttpError: {error:?}")).clone()
}

/// `assert.rejects(call, /part/)` with a literal part of the message.
#[track_caller]
pub fn assert_rejects<T: std::fmt::Debug>(result: rt::Result<T>, part: &str) {
    let error = result.unwrap_err();
    assert!(error.message().contains(part), "{error:?} does not say {part:?}");
}

/// A status answer without a price.
pub fn status(state: &str, detail: Value, public_ip: Value) -> Value {
    json!({ "state": state, "detail": detail, "publicIp": public_ip, "hourlyUsd": null })
}

impl Replay {
    /// How many requests used `method`.
    pub fn count(&self, method: &str) -> usize {
        self.requests.borrow().iter().filter(|entry| entry.method == method).count()
    }
    /// The body of the first POST.
    #[track_caller]
    pub fn posted(&self) -> Value {
        self.requests.borrow().iter().find(|entry| entry.method == "POST").expect("a POST").body.clone()
    }
    pub fn last(&self) -> super::super::fixtures::vm_replay::RecordedRequest {
        self.requests.borrow().last().expect("a request").clone()
    }
}

/// The ids of the offered sizes.
pub fn size_ids(offers: &ProviderOffers) -> Vec<&str> {
    offers.sizes.iter().map(|size| size.id.as_str()).collect()
}
pub fn region_ids(offers: &ProviderOffers) -> Vec<&str> {
    offers.regions.iter().map(|region| region.id.as_str()).collect()
}
pub fn image_ids(offers: &ProviderOffers) -> Vec<&str> {
    offers.images.iter().map(|image| image.id.as_str()).collect()
}
pub fn image_labels(offers: &ProviderOffers) -> Vec<&str> {
    offers.images.iter().map(|image| image.label.as_str()).collect()
}

/// Sizes are offered cheapest first, unknown prices last.
#[track_caller]
pub fn assert_cheapest_first(offers: &ProviderOffers) {
    assert!(offers.sizes.iter().map(|size| size.hourly_usd.unwrap_or(f64::INFINITY)).is_sorted());
}
