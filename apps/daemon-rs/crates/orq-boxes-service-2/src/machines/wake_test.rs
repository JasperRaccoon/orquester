//! Port of apps/daemon/src/machines/wake.test.ts
use super::*;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use serde_json::{Value, json};

const TARGET_MAC: &str = "02:00:5e:10:00:01";

fn target() -> WakeMachineView {
    WakeMachineView {
        machine_id: "ts:nTARGET".into(),
        name: "studio".into(),
        self_: false,
        os: MachineOs::Linux,
        visibility: MachineVisibility::Ask,
        box_id: Some("byo-studio".into()),
        wol: Some(StoredMachineWol {
            nics: vec![StoredWolNic {
                name: Some("enp6s0".into()),
                mac: TARGET_MAC.into(),
                ipv4: Some("192.168.50.21".into()),
                prefix_length: Some(24),
                broadcast: Some("192.168.50.255".into()),
                wol_enabled: Some(true),
                extra: Default::default(),
            }],
            updated_at: "2026-11-22T08:00:00.000Z".into(),
            extra: Default::default(),
        }),
    }
}

fn lan(ipv4: &str, prefix_length: i64, broadcast: &str, wired: bool) -> WakeLan {
    WakeLan { ipv4: ipv4.into(), prefix_length, broadcast: broadcast.into(), wired }
}
fn candidate(machine_id: &str, lans: Vec<WakeLan>) -> WakeSenderCandidate {
    WakeSenderCandidate { machine_id: machine_id.into(), name: machine_id.into(), self_: false, visibility: MachineVisibility::Free, lans }
}

/// a sender is chosen only on the network that holds the target's last address, wired first, and never the target itself
#[test]
fn a_sender_is_on_the_targets_network() {
    let nics = target().wol.unwrap().nics;
    let candidates = [
        candidate("ts:nWIFI", vec![lan("192.168.50.30", 24, "192.168.50.255", false)]),
        candidate("ts:nOTHERLAN", vec![lan("192.168.51.4", 24, "192.168.51.255", true)]),
        candidate("ts:nWIDER", vec![lan("10.1.0.9", 8, "10.255.255.255", true), lan("192.168.51.9", 23, "192.168.51.255", true)]),
        candidate("ts:nTARGET", vec![lan("192.168.50.21", 24, "192.168.50.255", true)]),
    ];
    let plan = plan_wake("ts:nTARGET", &nics, &candidates, MachineWakeOptions::default());
    let planned: Vec<_> = plan.iter().map(|attempt| (attempt.sender_id.as_str(), attempt.broadcast.as_str(), attempt.mac.as_str())).collect();
    // A /23 that holds 192.168.50.21 broadcasts on its own address.
    assert_eq!(planned, [("ts:nWIDER", "192.168.51.255", TARGET_MAC), ("ts:nWIFI", "192.168.50.255", TARGET_MAC)]);
    // A NIC with wake-on known to be off is never woken.
    let off = [StoredWolNic { wol_enabled: Some(false), ..nics[0].clone() }];
    let sender = [candidate("ts:nWIFI", vec![lan("192.168.50.30", 24, "192.168.50.255", true)])];
    assert!(plan_wake("ts:nTARGET", &off, &sender, MachineWakeOptions::default()).is_empty());
}

#[derive(Clone)]
struct Sender {
    view: WakeMachineView,
    link: Rc<LocalBoxConnection>,
}
struct SenderOptions {
    visibility: MachineVisibility,
    capabilities: Vec<BoxAgentCapability>,
    nic: BoxNic,
}
impl Default for SenderOptions {
    fn default() -> Self {
        Self {
            visibility: MachineVisibility::Free,
            capabilities: vec![BoxAgentCapability::WakeSender],
            nic: nic("02:00:5e:10:00:99", "192.168.50.4", "192.168.50.255"),
        }
    }
}

fn nic(mac: &str, ipv4: &str, broadcast: &str) -> BoxNic {
    BoxNic {
        name: "eth0".into(),
        mac: mac.into(),
        ipv4: Some(ipv4.into()),
        prefix_length: Some(24),
        broadcast: Some(broadcast.into()),
        wired: true,
        wol_enabled: None,
    }
}

fn sender(id: &str, options: SenderOptions) -> Sender {
    let box_id = format!("byo-{id}");
    Sender {
        view: WakeMachineView {
            machine_id: format!("ts:n{id}"),
            name: id.into(),
            self_: false,
            os: MachineOs::Windows,
            visibility: options.visibility,
            box_id: Some(box_id.clone()),
            wol: None,
        },
        link: local_box_connection(LocalBoxConnectionOptions {
            box_id: Some(box_id),
            capabilities: Some(options.capabilities),
            nics: Some(vec![options.nic]),
            ..Default::default()
        }),
    }
}

fn wake_with(senders: &[&Sender]) -> Rc<MachineWake> {
    let senders: Vec<Sender> = senders.iter().map(|sender| (*sender).clone()).collect();
    let links = senders.clone();
    MachineWake::new(MachineWakeDeps {
        machines: Rc::new(move || std::iter::once(target()).chain(senders.iter().map(|sender| sender.view.clone())).collect()),
        connection: Rc::new(move |box_id| {
            let link = links.iter().find(|sender| sender.view.box_id.as_deref() == Some(box_id))?.link.clone();
            Some(link)
        }),
        local: None,
    })
}

fn wake_calls(link: &LocalBoxConnection) -> Vec<Value> {
    link.calls.borrow().iter().filter(|call| call.method == "net.wake").map(|call| call.params.clone()).collect()
}
fn sent_by(via: &str) -> WakeMachineResponse {
    WakeMachineResponse { sent: true, via: Some(via.into()), problem: None }
}
const OWNER: MachineWakeOptions = MachineWakeOptions { agent: false };
const AGENT: MachineWakeOptions = MachineWakeOptions { agent: true };

/// a wake goes through a connected machine on the target's LAN that can send, onto that LAN's broadcast address
#[rt::test]
async fn a_wake_goes_through_a_machine_on_the_lan() {
    let minipc = sender("minipc", SenderOptions::default());
    let wake = wake_with(&[&minipc]);
    assert_eq!(wake.can_wake("ts:nTARGET", OWNER), MachineCanWake { can_wake: true, via: Some("ts:nminipc".into()) });
    assert_eq!(wake.wake("ts:nTARGET", OWNER).await.unwrap(), sent_by("ts:nminipc"));
    assert_eq!(wake_calls(&minipc.link), [json!({ "mac": TARGET_MAC, "broadcast": "192.168.50.255" })]);
}

/// with no sender on the target's subnet the wake is unavailable, says which subnet, and sends nothing
#[rt::test]
async fn no_sender_on_the_subnet_is_unavailable() {
    // Online but too old to send, offline, and on another LAN: none of them can.
    let old = sender("old", SenderOptions { capabilities: vec![], ..Default::default() });
    let asleep = sender("asleep", SenderOptions::default());
    asleep.link.set_connected(false);
    let away = sender("away", SenderOptions { nic: nic("02:00:5e:10:00:98", "192.168.1.4", "192.168.1.255"), ..Default::default() });
    let wake = wake_with(&[&old, &asleep, &away]);
    assert!(!wake.can_wake("ts:nTARGET", OWNER).can_wake);
    let result = wake.wake("ts:nTARGET", OWNER).await.unwrap();
    assert!(!result.sent);
    let problem = result.problem.unwrap();
    assert_eq!(problem.code, MachineProblemCode::WakeUnavailable);
    assert!(problem.message.contains("192.168.50.0/24"), "it names the subnet a sender is missing on");
    for entry in [&old, &away] {
        assert!(wake_calls(&entry.link).is_empty(), "{}", entry.view.name);
    }
}

/// the owner's wake may be sent by a Hidden machine; an agent's never is, and its answer does not name it
#[rt::test]
async fn a_hidden_machine_sends_only_the_owners_wake() {
    let hidden = sender("secretbox", SenderOptions { visibility: MachineVisibility::Hidden, ..Default::default() });
    let wake = wake_with(&[&hidden]);

    assert!(!wake.can_wake("ts:nTARGET", AGENT).can_wake);
    let refused = wake.wake("ts:nTARGET", AGENT).await.unwrap();
    assert!(!refused.sent);
    let problem = refused.problem.unwrap();
    assert!(!format!("{} {}", problem.message, problem.fix.unwrap_or_default()).contains("secretbox"));
    assert!(wake_calls(&hidden.link).is_empty());

    assert_eq!(wake.wake("ts:nTARGET", OWNER).await.unwrap(), sent_by("ts:nsecretbox"));
    assert_eq!(wake_calls(&hidden.link).len(), 1);
}
