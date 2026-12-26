//! Port of apps/daemon/src/boxes/temporary/routes.test.ts
//!
//! The temporary-box routes enforce ownership with the request's server-stamped principal: an agent reaches only its chat's boxes
//! (another's is 404), creates only for itself, and a person (no principal) reaches every temporary box but creates none.
use super::register_temporary_box_routes;
use fastify::{Fastify, Inject, InjectResponse, Payload};
use orq_api_5::api_pkg::{AgentPrincipal, BoxDestroyedReason, CallerPrincipal, temporary_box_routes};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use orq_boxes_temporary_1::boxes::temporary::testing::{FakeDestroyedBox, FakeForwardingHub, FakeTemporaryBoxes, box_summary};
use orq_boxes_temporary_1::boxes::temporary::tools::{TemporaryBoxTools, TemporaryBoxToolsDeps, TemporaryBoxesConnection};
use serde_json::{Value, json};
use std::rc::Rc;

/// Stands in for the principal hook: the test header names an agent chat (the daemon's nonce never travels in a test).
async fn app() -> (Fastify, Rc<FakeTemporaryBoxes>) {
    let of = |id: &str, thread: &str| {
        box_summary(|summary| {
            summary.id = id.into();
            summary.thread_id = Some(thread.into());
        })
    };
    let boxes = FakeTemporaryBoxes::new().add(of("box-a", "chat-a")).add(of("box-b", "chat-b"));
    let tools = TemporaryBoxTools::new(TemporaryBoxToolsDeps { is_chat_open: Some(Rc::new(|_| true)), ..Default::default() });
    // A hub that knows no box: TS's `{ get: () => undefined }`.
    let hub = FakeForwardingHub::new("none", local_box_connection(LocalBoxConnectionOptions::default()));
    tools.connect(TemporaryBoxesConnection::new(boxes.clone(), hub));
    let server = Fastify::default();
    server.on_request(|request, _reply| async move {
        if let Some(chat) = request.header("x-test-chat") {
            let principal = AgentPrincipal { thread_id: chat, project_path: "/w/acme/game".into(), ..Default::default() };
            request.set("principal", CallerPrincipal::Agent(principal));
        }
        Ok(Payload::Undefined)
    });
    register_temporary_box_routes(&server, tools);
    server.ready().await.unwrap();
    (server, boxes)
}

async fn call(server: &Fastify, method: &str, url: &str, chat: Option<&str>, payload: Option<Value>) -> InjectResponse {
    let mut request = Inject::new(method, url);
    if let Some(chat) = chat {
        request = request.header("x-test-chat", chat);
    }
    if let Some(payload) = payload {
        request = request.payload(payload);
    }
    server.inject(request).await.unwrap()
}

fn ids(response: &InjectResponse) -> Vec<String> {
    response.json().unwrap()["boxes"].as_array().unwrap().iter().map(|entry| entry["id"].as_str().unwrap().to_owned()).collect()
}

/// routes: list, get and delete reach only the calling chat's boxes; a person reaches all
#[rt::test]
async fn list_get_and_delete_reach_only_the_calling_chats_boxes() {
    let (server, boxes) = app().await;
    let list = temporary_box_routes::LIST;
    let (box_a, box_b) = (temporary_box_routes::box_("box-a"), temporary_box_routes::box_("box-b"));
    let chat_a = Some("chat-a");
    let listed = call(&server, "GET", list, chat_a, None).await;
    assert_eq!(listed.status_code, 200);
    assert_eq!(ids(&listed), ["box-a"]);
    let person = call(&server, "GET", &format!("{list}?threadId=chat-b"), None, None).await;
    assert_eq!(ids(&person), ["box-b"]);

    let foreign = call(&server, "GET", &box_b, chat_a, None).await;
    assert_eq!(foreign.status_code, 404);
    assert_eq!(foreign.json().unwrap()["code"], "BOX_NOT_FOUND");
    let own = call(&server, "GET", &box_a, chat_a, None).await;
    assert_eq!(own.json().unwrap()["box"]["id"], "box-a");

    let foreign_delete = call(&server, "DELETE", &box_b, chat_a, None).await;
    assert_eq!(foreign_delete.status_code, 404);
    assert_eq!(boxes.destroyed.borrow().len(), 0);
    let bad_reason = call(&server, "DELETE", &format!("{box_a}?reason=chat-closed"), chat_a, None).await;
    assert_eq!(bad_reason.status_code, 400);
    let deleted = call(&server, "DELETE", &format!("{box_a}?reason=provisioning-failed"), chat_a, None).await;
    assert_eq!(deleted.status_code, 200);
    assert_eq!(deleted.json().unwrap()["box"]["state"], "destroyed");
    assert_eq!(*boxes.destroyed.borrow(), [FakeDestroyedBox { box_id: "box-a".into(), reason: BoxDestroyedReason::ProvisioningFailed }]);
    let by_person = call(&server, "DELETE", &box_b, None, None).await;
    assert_eq!(by_person.status_code, 200);
    server.close().await.unwrap();
}

/// routes: create is for agent chats only, and the box belongs to the calling chat
#[rt::test]
async fn create_is_for_agent_chats_only_and_belongs_to_the_calling_chat() {
    let (server, boxes) = app().await;
    let list = temporary_box_routes::LIST;
    let payload = json!({
        "kind": "linux", "provider": "hetzner", "size": "cx22", "region": "fsn1", "lifetimeMinutes": 120, "purposeNote": "build"
    });
    let with = |key: &str, value: &str| {
        let mut payload = payload.clone();
        payload[key] = value.into();
        Some(payload)
    };
    let by_person = call(&server, "POST", list, None, Some(payload.clone())).await;
    assert_eq!(by_person.status_code, 403);
    let created = call(&server, "POST", list, Some("chat-a"), with("threadId", "chat-b")).await;
    assert_eq!(created.status_code, 200);
    assert_eq!(created.json().unwrap()["box"]["threadId"], "chat-a", "a body cannot name another chat");
    assert_eq!(boxes.created.borrow()[0].thread_id, "chat-a");
    let invalid = call(&server, "POST", list, Some("chat-a"), with("kind", "beos")).await;
    assert_eq!(invalid.status_code, 400);
    assert_eq!(invalid.json().unwrap()["code"], "BOX_INVALID_REQUEST");
    server.close().await.unwrap();
}
