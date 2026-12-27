//! Port of apps/daemon/src/devices/wiring.test.ts
use super::*;
use orq_api_5::api_pkg::{DEVICES_LEASE_CLOSED_EVENT, DeviceHostKind, DevicePlatform};
use orq_devices_1::devices::tools_port::DeviceToolsPort;
use orq_devices_3::devices::testing::{FakeActionExecutor, FakeDeviceHost, FakeHostFactory};
use rt::abort::AbortController;
use rt::json::{self, Value};
use rt::testing::temp_dir;
use serde_json::json;

#[derive(Default)]
struct FakePlugins {
    changed: Emitter<PluginsResponse>,
    enabled: Cell<bool>,
}
impl FakePlugins {
    fn set(&self, enabled: bool) {
        self.enabled.set(enabled);
        let info = json!({
            "id": "devices", "name": "Device simulators", "description": "", "source": {}, "provider": "", "scope": "global", "updates": false,
            "platform": "supported", "enabled": enabled, "current": null, "previous": null, "skippedVersion": null, "lastCheckAt": null,
            "lastError": null, "job": "idle"
        });
        self.changed.emit(&PluginsResponse { plugins: vec![json::from_value(info).unwrap()] });
    }
}
impl DaemonDevicesPlugins for FakePlugins {
    fn is_enabled(&self, _: PluginId) -> bool {
        self.enabled.get()
    }
    fn on_changed(&self, listener: Rc<dyn Fn(&PluginsResponse)>) -> Subscription {
        self.changed.on(move |response| listener(response))
    }
}

struct Published {
    channel: String,
    r#type: String,
    payload: Value,
}
#[derive(Default)]
struct FakeBroadcaster(RefCell<Vec<Published>>);
impl FakeBroadcaster {
    /// The `reason` of every closed lease.
    fn close_reasons(&self) -> Vec<String> {
        let published = self.0.borrow();
        let closed = published.iter().filter(|event| event.r#type == DEVICES_LEASE_CLOSED_EVENT);
        closed.map(|event| event.payload["reason"].as_str().unwrap().to_owned()).collect()
    }
}
impl EventPublisher for FakeBroadcaster {
    fn publish(&self, channel: &str, r#type: &str, payload: Value) {
        self.0.borrow_mut().push(Published { channel: channel.to_owned(), r#type: r#type.to_owned(), payload });
    }
}

/// "the service exists only while the plugin is on; off ends every lease; chats closing end theirs"
#[rt::test]
async fn the_service_exists_only_while_the_plugin_is_on_off_ends_every_lease_chats_closing_end_theirs() {
    let base_dir = temp_dir("orq-devices-wiring-");
    fs::mkdir(&base_dir.join("daemon"), MkdirOptions { recursive: true, ..Default::default() }).await.unwrap();
    let settings = json::stringify(&json!({ "version": 1, "settings": { "android": { "enabled": true } } }));
    fs::write_file(&devices_settings_path(base_dir.path()), settings).await.unwrap();
    let plugins = Rc::new(FakePlugins::default());
    let broadcaster = Rc::new(FakeBroadcaster::default());
    let hosts: Rc<RefCell<Vec<Rc<FakeDeviceHost>>>> = Rc::default();
    let made = hosts.clone();
    let devices = create_daemon_devices(DaemonDevicesDeps {
        base_dir: base_dir.path().to_owned(),
        env: Env::default(),
        plugins: plugins.clone(),
        broadcaster: broadcaster.clone(),
        boxes: Rc::new(|| None),
        thread_title: Rc::new(|_| None),
        thread_project: Rc::new(|_| None),
        thread_exists: Rc::new(|_| true),
        machine_access: None,
        logger: rt::console::silent(),
        factories: Some(Rc::new(move |_| {
            let host = FakeDeviceHost::local();
            made.borrow_mut().push(host.clone());
            vec![FakeHostFactory::new(DeviceHostKind::Local, &[DevicePlatform::Android], vec![host])]
        })),
        actions: Some(FakeActionExecutor::new()),
        idle_timer: Some(false),
    });
    let tool_changes = Rc::new(Cell::new(0));
    let counted = tool_changes.clone();
    devices.on_tools_change(Rc::new(move || counted.set(counted.get() + 1)));

    devices.start().await;
    assert!(devices.service().is_none());
    assert!(!devices.tools_available());

    plugins.set(true);
    devices.settled().await;
    let service = devices.service().unwrap();
    assert!(devices.tools_available());
    assert!(tool_changes.get() > 0);
    assert!(broadcaster.0.borrow().iter().all(|event| event.channel == DEVICES_CHANNEL));

    let abort = AbortController::new();
    for thread in ["t1", "t2"] {
        let input = json::from_value(json!({ "platform": "android" })).unwrap();
        service.tool_open(thread, input, &abort.signal()).await.unwrap();
    }
    devices.chat_closed("t1");
    service.flush().await;
    assert_eq!(broadcaster.close_reasons(), ["chat-closed"]);

    plugins.set(false);
    devices.settled().await;
    assert!(devices.service().is_none());
    assert!(!devices.tools_available());
    assert_eq!(broadcaster.close_reasons(), ["chat-closed", "plugin-off"]);
    assert_eq!(hosts.borrow()[0].released.borrow().len(), 2);

    // On again: a new service over the same files.
    plugins.set(true);
    devices.settled().await;
    assert!(devices.service().unwrap().lease_summaries(None).is_empty());

    devices.stop().await;
    assert!(devices.service().is_none());
    // After stop, the plugin switch is no longer followed.
    plugins.set(true);
    devices.settled().await;
    assert!(devices.service().is_none());
}
