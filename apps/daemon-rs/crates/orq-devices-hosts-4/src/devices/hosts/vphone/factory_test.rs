//! Port of apps/daemon/src/devices/hosts/vphone/factory.test.ts
use super::super::testing::FakeMacLink;
use super::*;
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxRawRequestHandler, BoxSetForwardsOptions, BoxWaitConnectedOptions, ProjectLocation,
};
use orq_config_3::config_pkg::{StoredBox, StoredDeviceLease, create_default_devices_settings_file};
use rt::Error;
use rt::events::Emitter;
use rt::testing::temp_dir;
use serde_json::{Value, json};

fn summary(id: &str, extra: Value) -> BoxSummary {
    let mut summary = json!({
        "id": id, "purpose": "machine", "kind": "macos", "provider": "byo", "providerLabel": "Your machines", "region": "", "regionLabel": "",
        "size": "", "sizeLabel": "", "image": null, "os": "darwin", "arch": "arm64", "state": "ready", "stateReason": null,
        "destroyedReason": null, "hourlyUsd": 0, "estimatedCostUsd": 0, "createdAt": "2026-10-27T09:00:00.000Z",
        "readyAt": "2026-10-27T09:01:00.000Z", "deadlineAt": null, "destroyedAt": null, "connected": true, "lastSeenAt": null, "project": null,
        "threadId": null, "purposeNote": null, "setup": [], "deviceHost": true, "byo": { "name": format!("Mac {id}"), "pairingExpiresAt": null }
    });
    rt::json::spread(summary.as_object_mut().unwrap(), &extra);
    rt::json::from_value(summary).unwrap()
}
/// `{ id }`: all the factory reads of a record.
fn record(id: &str) -> Rc<StoredBox> {
    let record = json!({
        "id": id, "purpose": "machine", "kind": "macos", "provider": "byo", "region": "", "size": "", "sizeLabel": "", "name": id, "os": "darwin",
        "hourlyUsd": 0, "createdAt": "2026-10-27T09:00:00.000Z", "readyAt": null, "deadlineAt": null, "state": "ready"
    });
    Rc::new(rt::json::from_value(record).unwrap())
}

#[derive(Default)]
struct FakeRegistry {
    boxes: RefCell<IndexMap<String, BoxSummary>>,
    events: Emitter<String>,
}
impl FakeRegistry {
    fn put(&self, id: &str, extra: Value) {
        self.boxes.borrow_mut().insert(id.to_owned(), summary(id, extra));
    }
    fn change(&self, id: &str, extra: Value) {
        self.put(id, extra);
        self.events.emit(&id.to_owned());
    }
}
#[async_trait(?Send)]
impl BoxRegistry for FakeRegistry {
    fn list(&self) -> Vec<Rc<StoredBox>> {
        self.boxes.borrow().keys().map(|id| record(id)).collect()
    }
    fn get(&self, _: &str) -> Option<Rc<StoredBox>> {
        None
    }
    fn summary(&self, box_id: &str) -> Option<BoxSummary> {
        self.boxes.borrow().get(box_id).cloned()
    }
    fn locate(&self, _: &str) -> ProjectLocation {
        ProjectLocation::Host
    }
    async fn require_connected(&self, _: &str) -> rt::Result<Option<Rc<dyn BoxConnection>>> {
        Err(Error::new("not modelled"))
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        self.events.on(move |box_id| listener(box_id))
    }
}

struct FakeHub(IndexMap<String, Rc<FakeMacLink>>);
#[async_trait(?Send)]
impl BoxHub for FakeHub {
    fn get(&self, box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        self.0.get(box_id).map(|link| link.clone() as Rc<dyn BoxConnection>)
    }
    async fn wait_connected(&self, _: &str, _: BoxWaitConnectedOptions) -> rt::Result<Rc<dyn BoxConnection>> {
        Err(Error::new("not modelled"))
    }
    async fn issue_bootstrap_token(&self, _: &str, _: i64) -> rt::Result<String> {
        Err(Error::new("not modelled"))
    }
    async fn revoke(&self, _: &str) -> rt::Result<()> {
        Err(Error::new("not modelled"))
    }
    async fn set_forwards(&self, _: &str, _: Vec<BoxForwardSpec>, _: BoxSetForwardsOptions) -> rt::Result<Vec<BoxForwardOutcome>> {
        Err(Error::new("not modelled"))
    }
    fn handle_raw(&self, _: &str, _: BoxRawRequestHandler) {}
    fn handle_channel(&self, _: BoxChannelKind, _: BoxChannelHandler) {}
    fn on_connection_change(&self, _: Rc<dyn Fn(&str, bool)>) -> Subscription {
        Subscription::new(|| {})
    }
}

struct Context {
    settings: RefCell<DevicesSettings>,
    hosts: RefCell<IndexMap<String, Rc<dyn DeviceHost>>>,
}
impl Context {
    fn ids(&self) -> Vec<String> {
        self.hosts.borrow().keys().cloned().collect()
    }
}
impl DeviceHostFactoryContext for Context {
    fn settings(&self) -> DevicesSettings {
        self.settings.borrow().clone()
    }
    fn active_leases(&self, _: &str) -> Vec<StoredDeviceLease> {
        Vec::new()
    }
    fn add_host(&self, host: Rc<dyn DeviceHost>) {
        self.hosts.borrow_mut().insert(host.id().to_owned(), host);
    }
    fn remove_host(&self, host_id: &str) {
        self.hosts.borrow_mut().shift_remove(host_id);
    }
    fn logger(&self) -> Rc<dyn Logger> {
        rt::console::silent()
    }
}

/// "the factory follows the box registry and the settings"
#[rt::test]
async fn the_factory_follows_the_box_registry_and_the_settings() {
    let dir = temp_dir("orq-vphone-factory-");
    let registry = Rc::new(FakeRegistry::default());
    for (id, extra) in [
        ("a", json!({})),
        ("b", json!({ "deviceHost": false })),
        ("paid", json!({ "provider": "blacksmith" })),
        ("linux", json!({ "kind": "linux", "os": "linux" })),
        ("pairing", json!({ "state": "pairing" })),
        ("destroyed", json!({ "state": "destroyed" })),
        ("off", json!({})),
    ] {
        registry.put(id, extra);
    }
    let link = FakeMacLink::new(Default::default());
    let boxes = VphoneHostBoxes { registry: registry.clone(), hub: Rc::new(FakeHub(IndexMap::from([("a".to_owned(), link.clone())]))) };
    let factory = create_vphone_host_factory(VphoneHostFactoryDeps {
        app_dir: dir.path().to_owned(),
        boxes: Rc::new(move || Some(boxes.clone())),
        logger: rt::console::silent(),
        machine_access: None,
    });
    let ctx = Rc::new(Context { settings: RefCell::new(create_default_devices_settings_file().settings), hosts: RefCell::default() });
    factory.start(ctx.clone()).await.unwrap();
    assert_eq!(ctx.ids(), [""; 0]);

    let mut settings = ctx.settings();
    let on = DevicesVphoneHostSettings { enabled: true, iphone_source: None, cloudos_source: None, extra: Default::default() };
    settings.research.vphone_hosts = registry.boxes.borrow().keys().filter(|id| *id != "off").map(|id| (id.clone(), on.clone())).collect();
    ctx.settings.replace(settings.clone());
    factory.settings_changed(&settings);
    assert_eq!(ctx.ids(), ["vphone:a"], "b is not marked for device simulators");
    let host = ctx.hosts.borrow()["vphone:a"].clone();
    assert_eq!(host.kind(), DeviceHostKind::Byo);
    let expected = json!({ "boxId": "a", "provider": "byo", "hourlyUsd": 0, "startedAt": "2026-10-27T09:01:00.000Z", "deadlineAt": null });
    assert_eq!(host.box_info(), Some(rt::json::from_value(expected).unwrap()));

    registry.change("a", json!({ "deviceHost": false }));
    assert_eq!(ctx.ids(), [""; 0]);

    registry.change("a", json!({}));
    assert_eq!(ctx.ids(), ["vphone:a"]);
    factory.stop(Default::default()).await.unwrap();
    assert_eq!(ctx.ids(), [""; 0]);
    link.close().await;
}
