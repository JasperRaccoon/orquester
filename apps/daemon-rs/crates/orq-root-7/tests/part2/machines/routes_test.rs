//! Port of apps/daemon/src/machines/routes.test.ts
use crate::support::{body, call, send};
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{BoxSummary, MachineOs, MachineSummary, RemoveByoMachineResponse, RestartMachineResponse, WakeMachineResponse, machine_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal, PRINCIPAL_TOKEN_HEADER};
use orq_boxes_remote_1::boxes::remote::exec::testing::box_record;
use orq_boxes_service_2::machines::ports::{MachineCanWake, MachineWakeOptions, MachineWakePort};
use orq_config_3::config_pkg::{StoredBox, machines_store_path};
use orq_machines_1::machines::registry::{MachineBoxConnection, MachineBoxSource, MachineRegistry, MachineRegistryDeps};
use orq_machines_1::machines::routes::{MachineRemoval, MachineRoutesDeps, register_machine_routes};
use orq_machines_1::machines::store::{MachinePolicyStore, MachinePolicyStoreOptions};
use orq_machines_1::machines::tailscale_peers::{TailnetReaderOptions, create_tailnet_reader};
use orq_mcp_6::mcp::principal::{mint_principal_token, register_principal_hook};
use rt::console::silent;
use rt::events::Subscription;
use rt::json::Value;
use rt::testing::{TempDir, fixture, temp_dir};
use rt::{Error, Result};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const JASPER: &str = "ts:nJASPER000CNTRL";
const MAC: &str = "ts:nMAC000000CNTRL";

/// The one paired machine (jasper, connected), and what was removed.
struct Boxes {
    records: RefCell<Vec<Rc<StoredBox>>>,
    removed: RefCell<Vec<String>>,
    /// What removing it could not delete.
    leftovers: Option<Vec<String>>,
}
#[async_trait(?Send)]
impl MachineBoxSource for Boxes {
    fn byo_records(&self) -> Vec<Rc<StoredBox>> {
        self.records.borrow().clone()
    }
    fn connection(&self, box_id: &str) -> Option<MachineBoxConnection> {
        (box_id == "byo-jasper").then(|| MachineBoxConnection { connected: true, hostname: "jasper".into(), os: MachineOs::Linux, elevated: true })
    }
    fn summary(&self, _box_id: &str) -> Option<BoxSummary> {
        None
    }
    fn on_change(&self, _listener: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| ())
    }
    async fn set_device_host(&self, _box_id: &str, _device_host: bool) -> Result<()> {
        Ok(())
    }
    async fn release(&self, _box_id: &str) -> Result<()> {
        Ok(())
    }
}
#[async_trait(?Send)]
impl MachineRemoval for Boxes {
    async fn remove_box(&self, box_id: &str) -> Result<RemoveByoMachineResponse> {
        self.removed.borrow_mut().push(box_id.to_owned());
        self.records.borrow_mut().retain(|record| record.id != box_id);
        Ok(RemoveByoMachineResponse { uninstalled: true, leftovers: self.leftovers.clone() })
    }
    fn pairing_enabled(&self) -> bool {
        true
    }
}

struct Harness {
    app: Fastify,
    registry: Rc<MachineRegistry>,
    boxes: Rc<Boxes>,
    store: Rc<MachinePolicyStore>,
    restarted: Rc<RefCell<Vec<String>>>,
    dir: TempDir,
}
impl Harness {
    async fn new() -> Self {
        Self::with(None, None).await
    }
    async fn with(machines_json: Option<&str>, leftovers: Option<Vec<String>>) -> Self {
        let dir = temp_dir("orq-machine-routes-");
        if let Some(text) = machines_json {
            dir.write("daemon/machines.json", text);
        }
        let jasper = box_record("byo-jasper", |record| {
            record.provider = "byo".into();
            record.purpose = "machine".into();
            record.machine_name = Some("jasper".into());
            record.state = "ready".into();
        });
        let boxes = Rc::new(Boxes { records: RefCell::new(vec![Rc::new(jasper)]), removed: RefCell::default(), leftovers });
        let store = MachinePolicyStore::new(MachinePolicyStoreOptions { path: machines_store_path(&dir), logger: Some(silent()) });
        let registry = MachineRegistry::new(MachineRegistryDeps {
            store: store.clone(),
            boxes: boxes.clone(),
            read_tailnet: create_tailnet_reader(TailnetReaderOptions {
                local_api: Some(Rc::new(|| Box::pin(async { Ok(fixture("machines/fixtures/localapi-status.json")) }))),
                cli: Some(Rc::new(|| Box::pin(async { Err(Error::new("unused")) }))),
            }),
            publish: Rc::new(|_| {}),
            now: None,
            logger: Some(silent()),
            poll_ms: Some(3_600_000),
        });
        registry.start().await;
        let restarted: Rc<RefCell<Vec<String>>> = Rc::default();
        let restarts = restarted.clone();
        let app = Fastify::new(FastifyOptions::default());
        register_principal_hook(&app);
        register_machine_routes(
            &app,
            MachineRoutesDeps {
                registry: registry.clone(),
                boxes: boxes.clone(),
                restart: Some(Rc::new(move |machine: MachineSummary| {
                    restarts.borrow_mut().push(machine.id);
                    Box::pin(async { Ok(RestartMachineResponse { restarting: true, problem: None }) })
                })),
                logger: Some(silent()),
            },
        );
        Self { app, registry, boxes, store, restarted, dir }
    }
    async fn owner(&self, method: &str, url: &str) -> InjectResponse {
        call(&self.app, method, url).await
    }
    async fn owner_sends(&self, method: &str, url: &str, payload: Value) -> InjectResponse {
        send(&self.app, method, url, payload).await
    }
    /// A request as an agent chat's tool makes it (a fresh single-use principal token).
    async fn as_agent(&self, method: &str, url: &str, payload: Option<Value>) -> InjectResponse {
        let minted = mint_principal_token(&CallerPrincipal::Agent(AgentPrincipal { thread_id: "chat-1".into(), ..Default::default() }));
        let request = Inject::new(method, url).header(PRINCIPAL_TOKEN_HEADER, minted.token.as_str());
        let request = match &payload {
            Some(payload) => request.json(payload),
            None => request,
        };
        let response = self.app.inject(request).await.unwrap();
        minted.release();
        response
    }
    async fn close(self) {
        self.app.close().await.unwrap();
        self.registry.stop().await;
    }
}

fn ids(list: &InjectResponse) -> Vec<String> {
    let mut ids: Vec<_> = body(list)["machines"].as_array().unwrap().iter().map(|machine| machine["id"].as_str().unwrap().to_owned()).collect();
    ids.sort();
    ids
}

/// a pairing's settings replace the saved ones, so a wrong user from an earlier attempt is not reused; only the owner sees them
#[rt::test]
async fn a_pairings_settings_replace_the_saved_ones_and_only_the_owner_sees_them() {
    let h = Harness::new().await;
    let mac = machine_routes::machine(MAC);
    let saved = async || body(&h.owner("GET", &mac).await)["machine"]["sshOverrides"].clone();
    h.owner_sends("POST", &machine_routes::pair_ssh(MAC), json!({ "user": "usuario", "port": 2222 })).await;
    assert_eq!(saved().await, json!({ "user": "usuario", "port": 2222 }));
    h.owner_sends("PATCH", &mac, json!({ "visibility": "free", "capabilities": { "commands": true } })).await;
    let as_seen_by_agent = h.as_agent("GET", &mac, None).await;
    assert_eq!(as_seen_by_agent.status_code, 200);
    assert_eq!(body(&as_seen_by_agent)["machine"].get("sshOverrides"), None, "agents never see them");
    h.owner_sends("POST", &machine_routes::pair_ssh(MAC), json!({ "port": 2222 })).await;
    assert_eq!(saved().await, json!({ "port": 2222 }), "the user left blank is cleared");
    h.close().await;
}

/// only the owner restarts a paired machine; an agent's restart never reaches it
#[rt::test]
async fn only_the_owner_restarts_a_paired_machine() {
    let h = Harness::new().await;
    let refused = h.as_agent("POST", &machine_routes::restart(JASPER), None).await;
    assert_eq!(refused.status_code, 403);
    assert_eq!(body(&refused)["code"], "MACHINE_OWNER_ONLY");
    assert!(h.restarted.borrow().is_empty());
    let owner = h.owner("POST", &machine_routes::restart(JASPER)).await;
    assert_eq!(body(&owner), json!({ "restarting": true }));
    assert_eq!(*h.restarted.borrow(), [JASPER]);
    h.close().await;
}

/// agents see only machines they may use: Hidden ones answer 404 like an unknown id, and only the owner changes a machine
#[rt::test]
async fn agents_see_only_machines_they_may_use_and_only_the_owner_changes_a_machine() {
    let h = Harness::new().await;
    let (jasper, mac) = (machine_routes::machine(JASPER), machine_routes::machine(MAC));
    // The owner: every peer, the daemon's own host and the paired machine (migrated to Ask first).
    let owner = body(&h.owner("GET", machine_routes::LIST).await);
    let machines = owner["machines"].as_array().unwrap();
    let of = |id: &str| machines.iter().find(|machine| machine["id"] == id).expect("listed");
    assert!(machines.iter().any(|machine| machine["self"] == true));
    assert_eq!(of(MAC)["visibility"], "hidden");
    assert_eq!(of(JASPER)["visibility"], "ask");
    assert_eq!(of(JASPER)["sudo"]["passwordless"], true);

    assert_eq!(ids(&h.as_agent("GET", machine_routes::LIST, None).await), [JASPER]);
    let hidden = h.as_agent("GET", &mac, None).await;
    let unknown = h.as_agent("GET", &machine_routes::machine("ts:nNOSUCH0000CNTRL"), None).await;
    assert_eq!(hidden.status_code, 404);
    assert_eq!(body(&hidden), body(&unknown));

    let patched = h.as_agent("PATCH", &jasper, Some(json!({ "visibility": "free" }))).await;
    assert_eq!(patched.status_code, 403);
    assert_eq!(body(&patched)["code"], "MACHINE_OWNER_ONLY");
    let paired = h.as_agent("POST", &machine_routes::pair_ssh(MAC), Some(json!({}))).await;
    assert_eq!(paired.status_code, 404, "a Hidden machine is not even there to pair");
    assert_eq!(h.as_agent("DELETE", &jasper, None).await.status_code, 403);

    assert_eq!(h.owner_sends("PATCH", &mac, json!({ "visibility": "public" })).await.status_code, 400);
    let shown = h.owner_sends("PATCH", &mac, json!({ "visibility": "free", "capabilities": { "commands": true } })).await;
    assert_eq!(shown.status_code, 200, "{}", shown.body());
    assert_eq!(ids(&h.as_agent("GET", machine_routes::LIST, None).await), [JASPER, MAC]);
    h.close().await;
}

/// pairing and waking without their features answer a named problem; removing a paired machine unpairs it and resets its policy
#[rt::test]
async fn pairing_and_waking_without_their_features_answer_a_named_problem_and_removing_unpairs() {
    let h = Harness::new().await;
    let jasper = machine_routes::machine(JASPER);
    let pair = body(&h.owner_sends("POST", &machine_routes::pair_ssh(MAC), json!({ "user": "mapacho", "port": 22 })).await);
    assert_eq!(pair["status"], "failed");
    assert_eq!(pair["problem"]["code"], "pair-bootstrap-failed");
    assert!(pair["problem"]["fix"].as_str().is_some_and(|fix| !fix.is_empty()));
    let again = h.owner_sends("POST", &machine_routes::pair_ssh(JASPER), json!({})).await;
    assert_eq!(body(&again)["code"], "MACHINE_ALREADY_PAIRED");
    let wake = body(&h.owner("POST", &machine_routes::wake(JASPER)).await);
    assert_eq!((&wake["sent"], &wake["via"], &wake["problem"]["code"]), (&json!(false), &Value::Null, &json!("wake-unavailable")));

    h.owner_sends("PATCH", &jasper, json!({ "visibility": "free" })).await;
    let gone = h.owner("DELETE", &jasper).await;
    assert_eq!(body(&gone), json!({ "uninstalled": true, "problems": [] }));
    assert_eq!(*h.boxes.removed.borrow(), ["byo-jasper"]);
    let after = &body(&h.owner("GET", &jasper).await)["machine"];
    assert_eq!((&after["state"], &after["visibility"], &after["boxId"]), (&json!("not-paired"), &json!("hidden"), &Value::Null));
    h.close().await;
}

/// a policy change that could not be written is an error and does not stay; the next one is saved
#[rt::test]
async fn a_policy_change_that_could_not_be_written_is_an_error_and_does_not_stay() {
    let h = Harness::new().await;
    h.store.flush().await;
    let (jasper, file) = (machine_routes::machine(JASPER), machines_store_path(&h.dir));
    // A directory in the file's place: no write can replace it.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let failed = h.owner_sends("PATCH", &jasper, json!({ "visibility": "free" })).await;
    assert_eq!(failed.status_code, 500);
    let failed = body(&failed);
    let message = failed["message"].as_str().unwrap();
    assert!(message.starts_with("Machine settings can't be saved: machines.json could not be written (E"), "{message}");
    std::fs::remove_dir_all(&file).unwrap();
    let other = h.owner_sends("PATCH", &machine_routes::machine(MAC), json!({ "visibility": "ask" })).await;
    assert_eq!(other.status_code, 200, "{}", other.body());
    let shown = body(&h.owner("GET", &jasper).await);
    assert_eq!(shown["machine"]["visibility"], "ask", "the refused change is not taken up later");
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["machines"][MAC]["visibility"], "ask");
    h.close().await;
}

/// a paired machine is removed even when its settings cannot be saved, and the answer names what could not be cleaned up
#[rt::test]
async fn a_paired_machine_is_removed_even_when_its_settings_cannot_be_saved() {
    let h = Harness::with(Some("{oops"), Some(vec!["/etc/systemd/system/ssh.service.d/orquester-oom.conf".into()])).await;
    let gone = h.owner("DELETE", &machine_routes::machine(JASPER)).await;
    assert_eq!(gone.status_code, 200, "{}", gone.body());
    assert_eq!(*h.boxes.removed.borrow(), ["byo-jasper"]);
    let answer = body(&gone);
    assert_eq!(answer["uninstalled"], true);
    let problems = answer["problems"].as_array().unwrap();
    assert_eq!(problems.iter().map(|problem| &problem["code"]).collect::<Vec<_>>(), ["sudo-unavailable", "settings-not-saved"]);
    assert!(problems[0]["message"].as_str().unwrap().contains("ssh.service.d/orquester-oom.conf"));
    assert!(problems[1]["message"].as_str().unwrap().contains("machines.json was corrupt"));
    h.close().await;
}

/// The wakes asked, and whether an agent asked.
#[derive(Default)]
struct Wake {
    asked: RefCell<Vec<(String, bool)>>,
}
#[async_trait(?Send)]
impl MachineWakePort for Wake {
    fn can_wake(&self, _machine_id: &str, _options: MachineWakeOptions) -> MachineCanWake {
        MachineCanWake { can_wake: true, via: None }
    }
    async fn wake(&self, machine_id: &str, options: MachineWakeOptions) -> Result<WakeMachineResponse> {
        self.asked.borrow_mut().push((machine_id.to_owned(), options.agent));
        Ok(WakeMachineResponse { sent: true, via: Some("ts:nMINIPC0000CNTRL".into()), problem: None })
    }
}

/// an agent wakes only a Free-use machine through the route, with an agent's senders; the owner wakes any with any sender
#[rt::test]
async fn an_agent_wakes_only_a_free_use_machine_through_the_route() {
    let h = Harness::new().await;
    let wake = Rc::new(Wake::default());
    h.registry.set_wake(Some(wake.clone()));
    let url = machine_routes::wake(JASPER);
    // jasper is Ask first: an agent needs wake_machine's card, which the route cannot stand in for.
    let refused = h.as_agent("POST", &url, None).await;
    assert_eq!(refused.status_code, 403);
    assert_eq!(body(&refused)["code"], "MACHINE_APPROVAL_REQUIRED");
    assert!(wake.asked.borrow().is_empty());
    assert_eq!(h.owner("POST", &url).await.status_code, 200);
    h.owner_sends("PATCH", &machine_routes::machine(JASPER), json!({ "visibility": "free" })).await;
    assert_eq!(h.as_agent("POST", &url, None).await.status_code, 200);
    assert_eq!(*wake.asked.borrow(), [(JASPER.to_owned(), false), (JASPER.to_owned(), true)]);
    h.close().await;
}
