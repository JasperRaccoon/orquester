//! Port of apps/daemon/src/machines/registry.test.ts
use super::super::store::MachinePolicyStoreOptions;
use super::super::tailscale_peers::{TailnetReaderOptions, create_tailnet_reader};
use super::*;
use orq_api_5::api_pkg::{BoxAgentCapability, PartialMachineCapabilities, WakeMachineResponse};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_remote_1::boxes::remote::exec::testing::box_record;
use orq_boxes_service_2::machines::wake::{MachineWake, MachineWakeDeps};
use orq_config_3::config_pkg::machines_store_path;
use rt::console::silent;
use rt::events::Emitter;
use rt::testing::{TempDir, fixture, temp_dir};
use rt::{Error, fs};
use serde_json::{Value, json};

const MAC: &str = "ts:nMAC000000CNTRL";
const JASPER: &str = "ts:nJASPER000CNTRL";
const MINIPC: &str = "ts:nMINIPC0000CNTRL";

/// The box side: BYO records and their links, with the calls the registry makes.
struct Boxes {
    records: RefCell<IndexMap<String, StoredBox>>,
    links: RefCell<IndexMap<String, MachineBoxConnection>>,
    device_host_calls: RefCell<Vec<(String, bool)>>,
    released: RefCell<Vec<String>>,
    changes: Emitter<()>,
}
impl Boxes {
    fn add(&self, id: &str, overrides: impl FnOnce(&mut StoredBox), link: Option<MachineBoxConnection>) {
        let record = box_record(id, |record| {
            record.provider = "byo".into();
            record.purpose = "machine".into();
            record.region = "own".into();
            record.size = "machine".into();
            record.state = if link.as_ref().is_some_and(|link| !link.connected) { "offline" } else { "ready" }.into();
            overrides(record);
        });
        self.records.borrow_mut().insert(id.to_owned(), record);
        if let Some(link) = link {
            self.links.borrow_mut().insert(id.to_owned(), link);
        }
        self.changes.emit(&());
    }
    /// The link of `id` changes; the registry has rebuilt when this resolves.
    async fn set_link(&self, id: &str, link: MachineBoxConnection) {
        self.links.borrow_mut().insert(id.to_owned(), link);
        self.changes.emit(&());
        after_microtasks(1).await;
    }
    fn edit(&self, id: &str, edit: impl FnOnce(&mut StoredBox)) {
        self.records.borrow_mut().get_mut(id).map(edit);
    }
}
#[async_trait(?Send)]
impl MachineBoxSource for Boxes {
    fn byo_records(&self) -> Vec<Rc<StoredBox>> {
        self.records.borrow().values().cloned().map(Rc::new).collect()
    }
    fn connection(&self, box_id: &str) -> Option<MachineBoxConnection> {
        self.links.borrow().get(box_id).cloned()
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changes.on(move |()| listener())
    }
    async fn set_device_host(&self, box_id: &str, device_host: bool) -> Result<()> {
        self.device_host_calls.borrow_mut().push((box_id.to_owned(), device_host));
        self.edit(box_id, |record| record.device_host = Some(device_host));
        Ok(())
    }
    async fn release(&self, box_id: &str) -> Result<()> {
        self.released.borrow_mut().push(box_id.to_owned());
        self.edit(box_id, |record| {
            record.purpose = "machine".into();
            record.thread_id = Some(None);
        });
        Ok(())
    }
}

fn link(connected: bool, hostname: &str, os: MachineOs) -> MachineBoxConnection {
    MachineBoxConnection { connected, hostname: hostname.into(), os, elevated: false }
}
fn named(name: &'static str) -> impl FnOnce(&mut StoredBox) {
    move |record| record.machine_name = Some(name.into())
}

struct Harness {
    dir: TempDir,
    boxes: Rc<Boxes>,
    /// The payloads of `machines.changed`.
    published: Rc<RefCell<Vec<MachinesResponse>>>,
    status: Rc<RefCell<Value>>,
}
struct Opened {
    registry: Rc<MachineRegistry>,
    store: Rc<MachinePolicyStore>,
}
impl Harness {
    fn new() -> Self {
        Self {
            dir: temp_dir("orq-machines-"),
            boxes: Rc::new(Boxes {
                records: RefCell::default(),
                links: RefCell::default(),
                device_host_calls: RefCell::default(),
                released: RefCell::default(),
                changes: Emitter::new(),
            }),
            published: Rc::default(),
            status: Rc::new(RefCell::new(json::parse(&fixture("machines/fixtures/localapi-status.json")).unwrap())),
        }
    }
    async fn open(&self) -> Opened {
        let store = MachinePolicyStore::new(MachinePolicyStoreOptions { path: machines_store_path(&self.dir), logger: Some(silent()) });
        let (status, published) = (self.status.clone(), self.published.clone());
        let registry = MachineRegistry::new(MachineRegistryDeps {
            store: store.clone(),
            boxes: self.boxes.clone(),
            read_tailnet: create_tailnet_reader(TailnetReaderOptions {
                local_api: Some(Rc::new(move || {
                    let body = status.borrow().to_string();
                    Box::pin(async move { Ok(body) })
                })),
                cli: Some(Rc::new(|| Box::pin(async { Err(Error::new("unused")) }))),
            }),
            publish: Rc::new(move |payload| published.borrow_mut().push(payload)),
            now: None,
            logger: Some(silent()),
            poll_ms: Some(3_600_000),
        });
        registry.start().await;
        Opened { registry, store }
    }
    async fn file(&self) -> Value {
        json::parse(&fs::read_file_to_string(&machines_store_path(&self.dir)).await.unwrap()).unwrap()
    }
    /// Sets `key` of the peer named `host_name`.
    fn set_peer(&self, host_name: &str, key: &str, value: Value) {
        let mut status = self.status.borrow_mut();
        let mut peers = status["Peer"].as_object_mut().unwrap().values_mut();
        peers.find(|peer| peer["HostName"] == host_name).unwrap()[key] = value;
    }
}

fn get(registry: &MachineRegistry, id: &str) -> Option<MachineSummary> {
    registry.get(id, &MachineViewer::Owner)
}
fn change(visibility: Option<MachineVisibility>, capabilities: Option<PartialMachineCapabilities>) -> UpdateMachineRequest {
    UpdateMachineRequest { visibility, capabilities, ssh: None }
}
const NOTHING: PartialMachineCapabilities = PartialMachineCapabilities { devices: None, commands: None, chats: None };

/// machines paired before policies migrate to Ask first with their device switch carried over; a new tailnet peer is Hidden with everything off
#[rt::test]
async fn paired_machines_migrate_to_ask_first() {
    let h = Harness::new();
    // Paired by command, never seen by orq-agent in this process: listed under its box id.
    let studio = |record: &mut StoredBox| {
        record.machine_name = Some("Studio".into());
        record.device_host = Some(true);
        record.kind = "macos".into();
    };
    h.boxes.add("byo-studio", studio, None);
    let Opened { registry, store } = h.open().await;

    let studio = get(&registry, "box:byo-studio").unwrap();
    assert_eq!(studio.visibility, MachineVisibility::Ask);
    assert_eq!(studio.capabilities, MachineCapabilities { devices: true, commands: true, chats: true });
    assert_eq!(studio.state, MachineState::Offline);
    let jasper = get(&registry, JASPER).unwrap();
    assert_eq!(jasper.state, MachineState::NotPaired);
    assert_eq!(jasper.visibility, MachineVisibility::Hidden);
    assert_eq!(jasper.capabilities, MachineCapabilities { devices: false, commands: false, chats: false });
    assert!(h.boxes.device_host_calls.borrow().is_empty(), "the migration changes nothing on the box");

    // The migration is written once and is what the next start reads.
    store.flush().await;
    let migrated = json!({ "visibility": "ask", "capabilities": { "devices": true, "commands": true, "chats": true }, "byoBoxId": "byo-studio" });
    assert_eq!(h.file().await["machines"]["box:byo-studio"], migrated);
    registry.stop().await;
    h.boxes.edit("byo-studio", |record| record.device_host = Some(false));
    let again = h.open().await;
    let studio = get(&again.registry, "box:byo-studio").unwrap();
    assert!(studio.capabilities.devices, "the stored policy wins over the box flag after migration");
    again.registry.stop().await;
}

/// a connected box is matched to its peer by the hostname orq-agent reports; two peers that both fit match nothing
#[rt::test]
async fn a_connected_box_is_matched_to_its_peer() {
    let h = Harness::new();
    let mac = |record: &mut StoredBox| {
        record.machine_name = Some("Mac".into());
        record.kind = "macos".into();
    };
    h.boxes.add("byo-mac", mac, None);
    let Opened { registry, store } = h.open().await;
    // Chosen while the box was known only by its id: the policy travels with it to the peer's id.
    registry.update_policy("box:byo-mac", change(Some(MachineVisibility::Free), None)).await.unwrap();
    h.boxes.set_link("byo-mac", link(true, "Eduards-MacBook-Pro.local", MachineOs::Macos)).await;

    let mac = get(&registry, MAC).unwrap();
    assert_eq!(mac.box_id.as_deref(), Some("byo-mac"), "the box record moved to the peer's id");
    assert_eq!(get(&registry, "box:byo-mac"), None);
    assert_eq!(mac.name, "Mac");
    assert_eq!(mac.hostname.as_deref(), Some("Eduard’s MacBook Pro"));
    assert_eq!(mac.dns_name.as_deref(), Some("eduards-macbook-pro.tail0000.ts.net"));
    assert_eq!(mac.state, MachineState::Ready);
    assert_eq!(mac.visibility, MachineVisibility::Free);
    store.flush().await;
    let file = h.file().await;
    assert_eq!(file["machines"][MAC]["byoBoxId"], "byo-mac");
    assert_eq!(file["machines"].get("box:byo-mac"), None);

    // A second online Linux peer that also calls itself jasper: no link either way.
    {
        let mut status = h.status.borrow_mut();
        let peers = status["Peer"].as_object_mut().unwrap();
        let (key, jasper) = peers.iter().find(|(_, peer)| peer["HostName"] == "jasper").unwrap();
        let (key, mut second) = (format!("{key}x"), jasper.clone());
        second["ID"] = json!("nJASPER2000CNTRL");
        second["DNSName"] = json!("jasper-1.tail0000.ts.net.");
        peers.insert(key, second);
    }
    registry.refresh().await;
    h.boxes.add("byo-jasper", named("jasper"), Some(link(true, "jasper", MachineOs::Linux)));
    after_microtasks(1).await;
    assert_eq!(get(&registry, "box:byo-jasper").unwrap().box_id.as_deref(), Some("byo-jasper"));
    assert_eq!(get(&registry, JASPER).unwrap().box_id, None);
    assert_eq!(get(&registry, "ts:nJASPER2000CNTRL").unwrap().box_id, None);
    registry.stop().await;
}

/// states: ready while orq-agent is connected, offline with the peer online, asleep (naming the fix) with the peer offline, pairing
#[rt::test]
async fn states_follow_the_link_and_the_peer() {
    let h = Harness::new();
    h.boxes.add("byo-jasper", named("jasper"), Some(link(true, "jasper", MachineOs::Linux)));
    let new_one = |record: &mut StoredBox| {
        record.machine_name = Some("New one".into());
        record.state = "pairing".into();
    };
    h.boxes.add("byo-new", new_one, None);
    let Opened { registry, .. } = h.open().await;
    assert_eq!(get(&registry, JASPER).unwrap().state, MachineState::Ready);
    assert_eq!(get(&registry, "box:byo-new").unwrap().state, MachineState::Pairing);
    let machines = registry.list(&MachineViewer::Owner).machines;
    assert_eq!(machines.iter().find(|machine| machine.self_ == Some(true)).unwrap().state, MachineState::Ready);

    h.boxes.set_link("byo-jasper", link(false, "jasper", MachineOs::Linux)).await;
    assert_eq!(get(&registry, JASPER).unwrap().state, MachineState::Offline);

    h.set_peer("jasper", "Online", json!(false));
    registry.refresh().await;
    let asleep = get(&registry, JASPER).unwrap();
    assert_eq!(asleep.state, MachineState::Asleep);
    assert_eq!(asleep.problems[0].code, MachineProblemCode::MachineAsleep);
    assert!(asleep.problems[0].fix.as_ref().unwrap().contains("Turn it on"));
    assert_eq!(asleep.box_id.as_deref(), Some("byo-jasper"), "a machine linked once stays linked while orq-agent is away");
    registry.stop().await;
}

#[derive(Default)]
struct Synced {
    entries: RefCell<Vec<Vec<MachineSshAccessEntry>>>,
    ready: Cell<bool>,
    changes: Emitter<()>,
}
#[async_trait(?Send)]
impl MachineSshAccessPort for Synced {
    async fn sync(&self, entries: Vec<MachineSshAccessEntry>) -> Result<()> {
        self.entries.borrow_mut().push(entries);
        Ok(())
    }
    fn machine_alias(&self, box_id: &str, _thread_id: Option<&str>) -> Option<MachineSshAlias> {
        self.ready.get().then(|| MachineSshAlias { alias: "orq-jasper".into(), command: format!("ssh -F {box_id}.conf orq-jasper") })
    }
    fn chat_alias(&self, thread_id: &str, box_id: &str) -> Option<MachineSshAlias> {
        Some(MachineSshAlias { alias: "orq-lent".into(), command: format!("ssh -F {thread_id}-{box_id}.conf orq-lent") })
    }
    fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.changes.on(move |()| listener())
    }
}

/// a policy change keeps the capability keys a newer version stored
#[rt::test]
async fn a_policy_change_keeps_the_capability_keys_a_newer_version_stored() {
    let h = Harness::new();
    let capabilities = json!({ "devices": false, "commands": true, "chats": false, "screens": true });
    let file = json!({ "version": 1, "machines": { MAC: { "visibility": "free", "capabilities": capabilities } } });
    h.dir.write("daemon/machines.json", file.to_string());
    let Opened { registry, .. } = h.open().await;
    registry.update_policy(MAC, change(Some(MachineVisibility::Ask), None)).await.unwrap();
    let written = &h.file().await["machines"][MAC];
    assert_eq!((&written["visibility"], &written["capabilities"]), (&json!("ask"), &capabilities));
    registry.stop().await;
}

/// a paired machine whose record has an unreadable field keeps the owner's policy and record
#[rt::test]
async fn an_unreadable_field_keeps_the_owners_policy_and_record() {
    let h = Harness::new();
    h.boxes.add("byo-studio", named("Studio"), None);
    let ssh = json!({ "user": "jasper", "port": "22" });
    let record = json!({ "visibility": "hidden", "capabilities": { "devices": "yes" }, "ssh": ssh, "byoBoxId": "byo-studio" });
    h.dir.write("daemon/machines.json", json!({ "version": 1, "machines": { "box:byo-studio": record } }).to_string());
    let Opened { registry, .. } = h.open().await;
    assert_eq!(get(&registry, "box:byo-studio").unwrap().visibility, MachineVisibility::Hidden);
    assert!(!registry.allows_box("byo-studio", MachineCapability::Commands));
    // The box connects: its record moves to the peer's id.
    h.boxes.set_link("byo-studio", link(true, "jasper", MachineOs::Linux)).await;
    registry.update_policy(JASPER, change(None, Some(PartialMachineCapabilities { chats: Some(true), ..NOTHING }))).await.unwrap();
    let written = &h.file().await["machines"][JASPER];
    assert_eq!((&written["visibility"], &written["ssh"]), (&json!("hidden"), &ssh));
    assert_eq!(written["capabilities"], json!({ "devices": false, "commands": false, "chats": true }));
    // Removed: nothing of the old policy comes back from the unreadable fields.
    h.boxes.records.borrow_mut().shift_remove("byo-studio");
    registry.reset_machine(JASPER).await.unwrap();
    assert_eq!(h.file().await["machines"][JASPER], json!({ "ssh": ssh }));
    registry.stop().await;
}

/// Hidden chosen for a machine whose stored visibility is unreadable is stored as hidden
#[rt::test]
async fn hidden_chosen_over_an_unreadable_visibility_is_stored() {
    let h = Harness::new();
    h.dir.write("daemon/machines.json", json!({ "version": 1, "machines": { MAC: { "visibility": ["free"] } } }).to_string());
    let Opened { registry, .. } = h.open().await;
    registry.update_policy(MAC, change(None, Some(PartialMachineCapabilities { chats: Some(true), ..NOTHING }))).await.unwrap();
    assert_eq!(h.file().await["machines"][MAC]["visibility"], json!(["free"]), "another change keeps the value a newer version may read");
    registry.update_policy(MAC, change(Some(MachineVisibility::Hidden), None)).await.unwrap();
    assert_eq!(h.file().await["machines"][MAC]["visibility"], "hidden");
    registry.stop().await;
}

/// a machine create_box cannot take says why, though it is ready
#[rt::test]
async fn a_machine_create_box_cannot_take_says_why() {
    let h = Harness::new();
    h.boxes.add("byo-jasper", named("jasper"), Some(link(true, "jasper", MachineOs::Linux)));
    let Opened { registry, .. } = h.open().await;
    let shown = || {
        let machine = get(&registry, JASPER).unwrap();
        (machine.state, machine.create_box_block)
    };
    assert_eq!(shown(), (MachineState::Ready, None));
    registry.update_policy(JASPER, change(None, Some(PartialMachineCapabilities { devices: Some(true), ..NOTHING }))).await.unwrap();
    registry.rebuild();
    assert_eq!(shown(), (MachineState::Ready, Some("kept for device simulators".into())));
    h.boxes.edit("byo-jasper", |record| {
        record.purpose = "temporary".into();
        record.thread_id = Some(Some("chat-1".into()));
    });
    registry.rebuild();
    assert_eq!(shown(), (MachineState::Ready, Some("in use by a chat or a project".into())));
    assert_eq!(get(&registry, MINIPC).unwrap().create_box_block.as_deref(), Some("not paired with Orquester"));
    registry.stop().await;
}

/// policy effects: the device switch reaches the box, Hidden refuses the box but never a rental and takes it back from its chat, Free use with SSH
/// gets the machine alias
#[rt::test]
async fn policy_effects_reach_the_box_and_its_alias() {
    let h = Harness::new();
    let lent = |record: &mut StoredBox| {
        record.machine_name = Some("jasper".into());
        record.purpose = "temporary".into();
        record.thread_id = Some(Some("chat-1".into()));
    };
    h.boxes.add("byo-jasper", lent, Some(link(true, "jasper", MachineOs::Linux)));
    let Opened { registry, .. } = h.open().await;
    let synced = Rc::new(Synced::default());
    registry.set_ssh_access(Some(synced.clone()));
    let notified = Rc::new(Cell::new(0));
    let count = notified.clone();
    registry.on_change(Rc::new(move || count.set(count.get() + 1)));
    let agent = MachineViewer::Agent { thread_id: Some("chat-1".into()) };

    registry.update_policy(JASPER, change(None, Some(PartialMachineCapabilities { devices: Some(true), ..NOTHING }))).await.unwrap();
    assert_eq!(*h.boxes.device_host_calls.borrow(), [("byo-jasper".to_owned(), true)]);
    assert!(registry.allows_box("byo-jasper", MachineCapability::Devices));
    assert!(registry.allows_box("byo-jasper", MachineCapability::Commands), "Ask first still lets a chat use it (after its card)");
    assert!(h.boxes.released.borrow().is_empty());
    assert_eq!(get(&registry, JASPER).unwrap().ssh_alias, None, "no machine alias while Ask first");
    let lent = registry.get(JASPER, &agent).unwrap().ssh_command;
    assert_eq!(lent.as_deref(), Some("ssh -F chat-1-byo-jasper.conf orq-lent"), "the chat it is lent to has its own");
    let other = MachineViewer::Agent { thread_id: Some("chat-2".into()) };
    assert_eq!(registry.get(JASPER, &other).unwrap().ssh_alias, None);

    registry.update_policy(JASPER, change(Some(MachineVisibility::Hidden), None)).await.unwrap();
    assert!(!registry.allows_box("byo-jasper", MachineCapability::Commands));
    assert!(!registry.allows_box("byo-jasper", MachineCapability::Devices));
    assert!(registry.allows_box("hetzner-box", MachineCapability::Commands), "a rental is never a machine");
    let last = h.boxes.device_host_calls.borrow().last().cloned();
    assert_eq!(last, Some(("byo-jasper".to_owned(), false)), "a Hidden machine hosts no device simulators");
    assert_eq!(*h.boxes.released.borrow(), ["byo-jasper"], "the chat that borrowed it gives it back");
    assert!(registry.list(&agent).machines.is_empty());
    assert_eq!(registry.get(JASPER, &agent), None);
    assert!(notified.get() >= 2);

    let free = change(Some(MachineVisibility::Free), Some(PartialMachineCapabilities { commands: Some(true), ..NOTHING }));
    registry.update_policy(JASPER, free).await.unwrap();
    assert_eq!(get(&registry, JASPER).unwrap().ssh_alias, None, "no alias before it works");
    synced.ready.set(true);
    synced.changes.emit(&());
    after_microtasks(1).await;
    let jasper = h.published.borrow().last().unwrap().machines.iter().find(|machine| machine.id == JASPER).cloned().unwrap();
    assert_eq!((jasper.ssh_alias.as_deref(), jasper.ssh_command.as_deref()), (Some("orq-jasper"), Some("ssh -F byo-jasper.conf orq-jasper")));
    let entry = MachineSshAccessEntry { machine_id: JASPER.into(), box_id: "byo-jasper".into(), alias: "jasper".into() };
    assert_eq!(synced.entries.borrow().last(), Some(&vec![entry]));
    registry.update_policy(JASPER, change(None, Some(PartialMachineCapabilities { commands: Some(false), ..NOTHING }))).await.unwrap();
    assert_eq!(synced.entries.borrow().last(), Some(&vec![]), "turning SSH off revokes the alias");
    let view = registry.list(&agent).machines;
    assert_eq!(view.iter().map(|machine| machine.id.as_str()).collect::<Vec<_>>(), [JASPER], "still visible for its other uses");
    assert!(!view.iter().any(|machine| machine.self_ == Some(true)), "the daemon's own host is never listed to agents");
    registry.stop().await;
}

/// a paired machine's wired NICs stay in machines.json while it sleeps, and Wake is offered and sent through a machine on its LAN
#[rt::test]
async fn wired_nics_are_kept_and_wake_goes_through_the_lan() {
    let h = Harness::new();
    h.set_peer("minipc-desktop-0000000", "Online", json!(true));
    h.boxes.add("byo-jasper", named("jasper"), Some(link(true, "jasper", MachineOs::Linux)));
    let windows = |record: &mut StoredBox| {
        record.machine_name = Some("minipc".into());
        record.kind = "windows".into();
    };
    h.boxes.add("byo-minipc", windows, Some(link(true, "minipc-desktop-0000000", MachineOs::Windows)));
    let nic = |name: &str, mac: &str, ipv4: &str| BoxNic {
        name: name.into(),
        mac: mac.into(),
        ipv4: Some(ipv4.into()),
        prefix_length: Some(24),
        broadcast: Some("192.168.50.255".into()),
        wired: true,
        wol_enabled: None,
    };
    let minipc = local_box_connection(LocalBoxConnectionOptions {
        box_id: Some("byo-minipc".into()),
        capabilities: Some(vec![BoxAgentCapability::WakeSender]),
        nics: Some(vec![nic("Ethernet", "02:00:5e:10:00:02", "192.168.50.4")]),
        ..Default::default()
    });
    let open = async || {
        let opened = h.open().await;
        let (registry, minipc) = (opened.registry.clone(), minipc.clone());
        opened.registry.set_wake(Some(MachineWake::new(MachineWakeDeps {
            machines: Rc::new(move || registry.wake_machines()),
            connection: Rc::new(move |box_id| (box_id == "byo-minipc").then(|| -> Rc<dyn BoxConnection> { minipc.clone() })),
            local: None,
        })));
        opened.registry
    };
    let first = open().await;
    let wired = nic("enp6s0", "02:00:5e:10:00:01", "192.168.50.21");
    let wifi = BoxNic { wired: false, ..nic("wlp3s0", "02:00:5e:10:00:03", "192.168.50.22") };
    first.record_nics("byo-jasper", &[wired.clone(), wifi]).await;
    // Going to sleep: the link loses its address, then orq-agent goes away and the peer goes offline.
    let unplugged = BoxNic { ipv4: None, prefix_length: None, broadcast: None, wol_enabled: Some(true), ..wired };
    first.record_nics("byo-jasper", &[unplugged]).await;
    h.boxes.links.borrow_mut().get_mut("byo-jasper").unwrap().connected = false;
    h.boxes.changes.emit(&());
    h.set_peer("jasper", "Online", json!(false));
    first.refresh().await;
    first.stop().await;
    first.set_wake(None);

    let kept = json!([{ "name": "enp6s0", "mac": "02:00:5e:10:00:01", "ipv4": "192.168.50.21", "prefixLength": 24, "broadcast": "192.168.50.255", "wolEnabled": true }]);
    assert_eq!(h.file().await["machines"][JASPER]["wol"]["nics"], kept);

    // After a restart, with jasper still asleep.
    let registry = open().await;
    let jasper = get(&registry, JASPER).unwrap();
    assert_eq!(jasper.state, MachineState::Asleep);
    assert_eq!(jasper.wake, MachineWakeInfo { can_wake: true, via: Some(MINIPC.into()) });
    let woken = registry.wake_port().unwrap().wake(JASPER, MachineWakeOptions::default()).await.unwrap();
    assert_eq!(woken, WakeMachineResponse { sent: true, via: Some(MINIPC.into()), problem: None });
    let calls: Vec<Value> = minipc.calls.borrow().iter().filter(|call| call.method == "net.wake").map(|call| call.params.clone()).collect();
    assert_eq!(calls, [json!({ "mac": "02:00:5e:10:00:01", "broadcast": "192.168.50.255" })]);
    registry.stop().await;
    registry.set_wake(None);
}

/// A record's keys stand as TS's spreads put them: what a removal dropped comes back behind what stayed, and a box's record moving onto its
/// peer's key keeps the loser's order (not in the TypeScript tests).
#[rt::test]
async fn a_records_keys_stand_where_the_spreads_put_them() {
    let keys = |record: &StoredMachine| serde_json::to_value(record).unwrap().as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(" ");
    let read = |value: Value| serde_json::from_value::<StoredMachine>(value).unwrap();
    let policy = json!({ "visibility": "free", "capabilities": {}, "ssh": { "user": "me" }, "byoBoxId": "b", "updatedAt": "2026-10-20T12:00:00.000Z" });

    let mut records = IndexMap::from([(MAC.to_owned(), read(policy.clone()))]);
    forget(&mut records, MAC);
    let record = &mut records[MAC];
    record.visibility = Some("ask".into());
    record.updated_at = Some("2026-10-21T12:00:00.000Z".into());
    assert_eq!(keys(record), "ssh visibility updatedAt");

    let at_peer = read(json!({ "wol": { "nics": [], "updatedAt": "at" }, "ssh": { "port": 22 } }));
    let record = moved(Some(read(policy)), Some(at_peer), "b2");
    assert_eq!(keys(&record), "wol ssh visibility capabilities byoBoxId updatedAt");
    assert_eq!((record.ssh.unwrap().user.as_deref(), record.byo_box_id.as_deref()), (Some("me"), Some("b2")));
}
