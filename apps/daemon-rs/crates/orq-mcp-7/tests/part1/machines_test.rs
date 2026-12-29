//! Port of apps/daemon/src/mcp/tools/machines.test.ts
//!
//! `wake_machine` through the executor: what the daemon shows the chat decides it. A machine the daemon does not show this chat (Hidden
//! answers 404 like an unknown id) is refused with no card, an Ask-first one wakes only after its card, a Free-use one without one.
use crate::assert_matches_re;
use crate::support::*;
use orq_api_5::api_pkg::{ApprovalFamily, MachineVisibility, WakeMachineResponse, machine_routes};
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_3::mcp::testing::{Call, FakeDaemonApi};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalOutcome, ThreadCaller};
use serde_json::{Value, json};
use std::rc::Rc;

const STUDIO: &str = "ts:nSTUDIO";
const MINIPC: &str = "ts:nMINIPC";

fn summary(id: &str, name: &str, visibility: MachineVisibility, state: &str) -> Value {
    let asleep = state == "asleep";
    let wake = if asleep { json!({ "canWake": true, "via": MINIPC }) } else { json!({ "canWake": false }) };
    json!({
        "id": id, "name": name, "hostname": name, "dnsName": format!("{name}.tail0000.ts.net"), "os": "linux", "tailnetIps": [],
        "online": !asleep, "lastSeenAt": null, "state": state, "visibility": visibility,
        "capabilities": { "devices": false, "commands": true, "chats": false }, "boxId": format!("byo-{name}"), "wake": wake, "sudo": {}, "problems": [],
    })
}

/// The daemon as this chat sees it: no `visibility`: the studio is Hidden (404, like an unknown id).
fn daemon(visibility: Option<MachineVisibility>) -> Rc<FakeDaemonApi> {
    let api = FakeDaemonApi::new();
    let studio = visibility.map(|visibility| summary(STUDIO, "studio", visibility, "asleep"));
    let machines: Vec<Value> = studio.iter().cloned().chain([summary(MINIPC, "minipc", MachineVisibility::Free, "ready")]).collect();
    api.serve("GET", machine_routes::LIST, 200, json!({ "machines": machines, "problems": [] }));
    match studio {
        Some(studio) => api.serve("GET", &machine_routes::machine(STUDIO), 200, json!({ "machine": studio })),
        None => {
            let unknown = json!({ "code": "MACHINE_NOT_FOUND", "message": "No such machine." });
            api.serve("GET", &machine_routes::machine(STUDIO), 404, unknown)
        }
    };
    // As the daemon's route: an agent wakes only a Free-use machine there.
    if visibility == Some(MachineVisibility::Free) {
        api.serve("POST", &machine_routes::wake(STUDIO), 200, json!({ "sent": true, "via": MINIPC }));
    } else {
        api.serve("POST", &machine_routes::wake(STUDIO), 403, json!({ "code": "MACHINE_APPROVAL_REQUIRED", "message": "Ask first." }));
    }
    // After a card: the daemon-internal wake.
    let recorder = Rc::downgrade(&api);
    api.optional.borrow_mut().machine_wake_approved = Some(Rc::new(move |machine_id, _| {
        let path = format!("internal:approved-wake:{machine_id}");
        recorder.upgrade().unwrap().calls.borrow_mut().push(Call { method: DaemonMethod::Post, path, query: None, body: None });
        Box::pin(async { Ok(Ok(WakeMachineResponse { sent: true, via: Some(MINIPC.into()), problem: None })) })
    }));
    api
}

async fn wake(api: &Rc<FakeDaemonApi>, port: &Rc<FakeApprovalPort>) -> (bool, Value) {
    let chat = ThreadCaller { title: "Lab".into(), ..chat_of("/w/acme/lab") };
    let result = execute(&approvals(Some(port)), api, chat, "wake_machine", json!({ "machine_id": STUDIO })).await;
    (is_error(&result), body(&result))
}

fn wakes(api: &FakeDaemonApi) -> usize {
    let paths = [machine_routes::wake(STUDIO), format!("internal:approved-wake:{STUDIO}")];
    api.calls.borrow().iter().filter(|call| call.method == DaemonMethod::Post && paths.contains(&call.path)).count()
}

/// list_machines gives the command that reaches a machine, and why create_box cannot take one
#[rt::test]
async fn list_machines_gives_the_command_and_the_block() {
    let api = FakeDaemonApi::new();
    let mut free = summary(STUDIO, "studio", MachineVisibility::Free, "ready");
    free["sshAlias"] = "orq-studio".into();
    free["sshCommand"] = "ssh -F /h/studio.conf orq-studio".into();
    let mut kept = summary(MINIPC, "minipc", MachineVisibility::Free, "ready");
    kept["createBoxBlock"] = "kept for device simulators".into();
    api.serve("GET", machine_routes::LIST, 200, json!({ "machines": [free, kept], "problems": [] }));
    let listed = body(&execute(&approvals(None), &api, chat_of("/w/acme/lab"), "list_machines", json!({})).await);
    let shown = |index: usize| ["can_create_box", "create_box_block", "ssh_command"].map(|key| listed["machines"][index][key].clone());
    assert_eq!(shown(0), [json!(true), Value::Null, json!("ssh -F /h/studio.conf orq-studio")]);
    assert_eq!(shown(1), [json!(false), json!("kept for device simulators"), Value::Null]);
}

/// wake_machine: a Hidden machine (the daemon answers it as unknown) is refused with no card and no wake
#[rt::test]
async fn a_hidden_machine_is_refused_with_no_card() {
    let (api, port) = (daemon(None), FakeApprovalPort::new());
    let (is_error, hidden) = wake(&api, &port).await;
    assert!(is_error);
    assert_eq!(hidden["code"], "MACHINE_NOT_FOUND");
    assert_eq!((card_count(&port), wakes(&api)), (0, 0));
}

/// wake_machine: an Ask-first machine wakes only after the owner approves its card; a Free-use one without a card
#[rt::test]
async fn an_ask_first_machine_wakes_after_its_card() {
    let denied = daemon(Some(MachineVisibility::Ask));
    let deny = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: None });
    assert!(wake(&denied, &deny).await.0);
    assert_eq!(card_count(&deny), 1);
    assert_eq!(card(&deny, 0).family, ApprovalFamily::Machines);
    assert_matches_re!(card(&deny, 0).title, r"studio");
    assert_eq!(wakes(&denied), 0);

    let (asked, approve) = (daemon(Some(MachineVisibility::Ask)), FakeApprovalPort::new());
    let (is_error, woken) = wake(&asked, &approve).await;
    assert!(!is_error, "{woken}");
    assert_eq!(card_count(&approve), 1);
    assert_eq!((&woken["sent"], &woken["sent_via"]), (&json!(true), &json!("minipc")));
    assert_eq!(wakes(&asked), 1);

    let (free, none) = (daemon(Some(MachineVisibility::Free)), FakeApprovalPort::new());
    assert_eq!(wake(&free, &none).await.1["sent"], true);
    assert_eq!((card_count(&none), wakes(&free)), (0, 1));
}
