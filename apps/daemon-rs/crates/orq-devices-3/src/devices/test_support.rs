//! What the tests of this folder share.
use super::testing::{FakeDeviceHost, FakeHostFactory, TestDeviceService};
use orq_api_5::api_pkg::{DeviceHostKind, DeviceHostStatus, DeviceLeaseSummary, DevicePlatform, DevicesEventType};
use orq_config_3::config_pkg::StoredDeviceLease;
use orq_devices_1::devices::errors::DeviceError;
use orq_devices_1::devices::host::{DeviceHost, DeviceHostFactory, DeviceHostState};
use orq_devices_1::devices::tools_port::{DeviceToolActionResult, DeviceToolCloseResult, DeviceToolOpenResult, DeviceToolsPort};
use rt::abort::AbortSignal;
use rt::json::{Value, from_value};
use rt::{Promise, Regex};
use serde::de::DeserializeOwned;
use serde_json::json;
use std::rc::Rc;

/// A wire value from its JSON.
#[track_caller]
pub fn of<T: DeserializeOwned>(value: Value) -> T {
    from_value(value).unwrap()
}

/// `value` with the top-level keys of `over` over its own.
pub fn with(mut value: Value, over: Value) -> Value {
    if let (Value::Object(value), Value::Object(over)) = (&mut value, over) {
        value.extend(over);
    }
    value
}

/// A ready agent lease of a Pixel 9 on `local`, with the keys of `over` over it.
pub fn lease(over: Value) -> StoredDeviceLease {
    let base = json!({
        "id": "lease-1", "threadId": "thread-1", "hostId": "local", "deviceId": "emulator-5554", "platform": "android", "profile": "pixel-9",
        "name": "Pixel 9", "osVersion": "Android 15", "state": "ready", "controller": "agent", "openedBy": "agent",
        "createdAt": "2026-10-27T00:00:00.000Z", "lastUsedAt": "2026-10-27T00:00:00.000Z"
    });
    of(with(base, over))
}

/// The refusal in an answer. Panics on a success and on any other error.
#[track_caller]
pub fn refusal<T>(result: rt::Result<T>) -> DeviceError {
    let Err(error) = result else { panic!("expected a refusal") };
    error.downcast_ref::<DeviceError>().cloned().unwrap_or_else(|| panic!("unexpected: {error}"))
}

/// Checks that `result` is a refusal with `code` whose message matches `pattern`.
#[track_caller]
pub fn refused<T>(result: rt::Result<T>, code: &str, pattern: &str) {
    let error = refusal(result);
    assert_eq!(error.code.as_str(), code, "{}", error.message);
    matches(&error.message, pattern);
}

/// `assert.match`.
#[track_caller]
pub fn matches(text: &str, pattern: &str) {
    assert!(Regex::new(pattern, "").unwrap().test(text), "{text:?} does not match {pattern}");
}

/// The refusal's code, or `None` for a success.
#[track_caller]
pub fn code_of<T>(result: rt::Result<T>) -> Option<&'static str> {
    result.is_err().then(|| refusal(result).code.as_str())
}

/// `await new Promise((resolve) => setImmediate(resolve))`.
pub async fn immediate() {
    rt::promise::after_microtasks(32).await;
}

pub fn status(status: DeviceHostStatus, detail: Option<&str>) -> DeviceHostState {
    DeviceHostState { status, detail: detail.map(str::to_owned) }
}

/// `new FakeHostFactory(kind, [platform], hosts)`.
pub fn factory(kind: DeviceHostKind, platform: DevicePlatform, hosts: &[&Rc<FakeDeviceHost>]) -> Rc<FakeHostFactory> {
    FakeHostFactory::new(kind, &[platform], hosts.iter().map(|host| -> Rc<dyn DeviceHost> { (*host).clone() }).collect())
}

/// The factory of this machine's Android host.
pub fn local(host: &Rc<FakeDeviceHost>) -> Vec<Rc<dyn DeviceHostFactory>> {
    vec![factory(DeviceHostKind::Local, DevicePlatform::Android, &[host])]
}

/// `service.toolOpen(thread, input, signal)`, started now.
pub fn open_with(t: &TestDeviceService, thread: &str, input: Value, signal: &AbortSignal) -> Promise<rt::Result<DeviceToolOpenResult>> {
    let (service, thread, signal) = (t.service.clone(), thread.to_owned(), signal.clone());
    rt::spawn(async move { service.tool_open(&thread, of(input), &signal).await })
}
pub fn open(t: &TestDeviceService, thread: &str, input: Value) -> Promise<rt::Result<DeviceToolOpenResult>> {
    open_with(t, thread, input, &AbortSignal::never())
}
/// `toolOpen(thread, { platform: "android" })`.
pub fn open_android(t: &TestDeviceService, thread: &str) -> Promise<rt::Result<DeviceToolOpenResult>> {
    open(t, thread, json!({ "platform": "android" }))
}
pub async fn act(t: &TestDeviceService, thread: &str, device: Option<&str>, input: Value) -> rt::Result<DeviceToolActionResult> {
    t.service.tool_action(thread, device, of(input), &AbortSignal::never()).await
}
pub async fn close(t: &TestDeviceService, thread: &str, input: Value) -> rt::Result<DeviceToolCloseResult> {
    t.service.tool_close(thread, of(input)).await
}

/// The payload of the next `devices.lease` event of lease `id` (any when `None`) in `state`.
pub fn next_lease(t: &TestDeviceService, id: Option<&str>, state: &'static str) -> Promise<Value> {
    let id = id.map(str::to_owned);
    t.next_event(move |kind, payload| {
        let lease = &payload["lease"];
        kind == DevicesEventType::Lease && lease["state"] == state && id.as_ref().is_none_or(|id| lease["id"] == id.as_str())
    })
}

pub fn ids(leases: &[DeviceLeaseSummary]) -> Vec<&str> {
    leases.iter().map(|lease| lease.id.as_str()).collect()
}
