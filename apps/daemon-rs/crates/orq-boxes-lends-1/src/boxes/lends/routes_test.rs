//! Port of apps/daemon/src/boxes/lends/routes.test.ts
//!
//! The account-lend routes enforce ownership with the request's server-stamped principal: an agent reaches its chat's project box and its own temporary
//! boxes, and ends only its own lends; a person reaches every box but starts no lend; an external MCP client reaches none.
use super::super::testing::{BOX, HOUR, LendWorld, NOW, chat, lend_world};
use super::*;
use fastify::{Inject, InjectResponse};
use orq_api_5::api_pkg::{BoxLendAgent, CallerPrincipal};
use orq_boxes_github_1::boxes::broker::testing::stored_box;
use orq_config_3::config_pkg::StoredBox;
use serde_json::Value;

const CLAUDE: &str = "11111111-1111-4111-8111-111111111111";

fn lend() -> Value {
    json!({ "accounts": [{ "agent": "claude", "accountId": CLAUDE }], "minutes": 240, "purposeNote": "paid evals" })
}

async fn app(w: &LendWorld) -> Fastify {
    let server = Fastify::default();
    server.on_request(|request, _reply| async move {
        if let Some(principal) = request.header("x-test-principal") {
            request.set("principal", rt::json::parse_as::<CallerPrincipal>(&principal)?);
        }
        Ok(())
    });
    let lends = w.lends.clone();
    register_account_lend_routes(&server, Rc::new(move || Some(lends.clone())));
    server.ready().await.unwrap();
    server
}

/// `principal`: `None` is a person.
async fn call(server: &Fastify, method: &str, url: &str, principal: Option<&CallerPrincipal>, payload: Option<Value>) -> InjectResponse {
    let mut request = Inject::new(method, url);
    if let Some(principal) = principal {
        request = request.header("x-test-principal", rt::json::stringify(principal));
    }
    if let Some(payload) = payload {
        request = request.json(&payload);
    }
    server.inject(request).await.unwrap()
}

/// "a chat in the box's project lends, sees and returns its own; other callers reach what the rule says"
#[rt::test(paused)]
async fn a_chat_in_the_boxs_project_lends_sees_and_returns_its_own() {
    let w = lend_world(|_| {}).await;
    w.add_account(BoxLendAgent::Claude, CLAUDE, "ana@example.com", NOW + 8 * HOUR);
    let server = app(&w).await;
    let box_ = account_lend_routes::box_(BOX);
    let (mine, other) = (chat("chat-1", None), chat("chat-2", None));

    // The card's preview, then the approved lend.
    let preview = call(&server, "POST", &account_lend_routes::preview(BOX), Some(&mine), Some(json!({ "claude": ["ana"] }))).await;
    assert_eq!(preview.status_code, 200);
    assert_eq!(preview.json().unwrap()["accounts"][0]["accountId"], CLAUDE);
    let lent = call(&server, "POST", &box_, Some(&mine), Some(lend())).await;
    assert_eq!(lent.status_code, 200);
    let lend_id = lent.json().unwrap()["lent"][0]["id"].as_str().unwrap().to_owned();
    assert!(!lent.body().contains(&format!("{CLAUDE}-access")), "no route returns a token");

    // A chat of another project: the box reads as not found, everywhere.
    let outsider = chat("outsider", Some("/ws/other/project"));
    let one = account_lend_routes::lend(BOX, &lend_id);
    for (method, url) in [("POST", &account_lend_routes::preview(BOX)), ("POST", &box_), ("DELETE", &box_), ("DELETE", &one)] {
        let refused = call(&server, method, url, Some(&outsider), (method == "POST").then(lend)).await;
        assert_eq!(refused.status_code, 404, "{method} {url}");
        assert_eq!(refused.json().unwrap()["code"], "BOX_NOT_FOUND");
    }
    // An external client reaches nothing; a person starts no lend.
    let external = CallerPrincipal::External { credential_id: None };
    assert_eq!(call(&server, "GET", account_lend_routes::ALL, Some(&external), None).await.status_code, 403);
    assert_eq!(call(&server, "DELETE", &box_, Some(&external), None).await.status_code, 403);
    assert_eq!(call(&server, "POST", &box_, None, Some(lend())).await.status_code, 403);

    // A second chat of the project shares the box, not the first one's lend.
    assert_eq!(call(&server, "DELETE", &one, Some(&other), None).await.status_code, 404);
    call(&server, "DELETE", &box_, Some(&other), None).await;
    assert_eq!(call(&server, "GET", account_lend_routes::ALL, Some(&other), None).await.json().unwrap()["lends"], json!([]));
    let own = call(&server, "GET", account_lend_routes::ALL, Some(&mine), None).await.json().unwrap();
    let own: Vec<_> = own["lends"].as_array().unwrap().iter().map(|lend| (lend["id"].as_str().unwrap(), lend["boxId"].as_str().unwrap())).collect();
    assert_eq!(own, [(&*lend_id, BOX)]);
    let all = call(&server, "GET", account_lend_routes::ALL, None, None).await.json().unwrap();
    assert_eq!(all["lends"].as_array().unwrap().len(), 1, "a person sees every lend");

    // A person's `threadId` limits an end to one chat.
    let scoped = call(&server, "DELETE", &format!("{box_}?threadId=chat-2"), None, None).await;
    assert_eq!(scoped.json().unwrap()["lends"].as_array().unwrap().len(), 1);
    let ended = call(&server, "DELETE", &one, Some(&mine), None).await;
    assert_eq!(ended.status_code, 200);
    assert_eq!(ended.json().unwrap()["lends"], json!([]));
    assert_eq!(w.read_vm(&w.vm_path(BoxLendAgent::Claude, CLAUDE)).await, None);
    assert_eq!(call(&server, "DELETE", &one, None, None).await.status_code, 404);
}

/// "a temporary box is its own chat's alone; a person ends any lend on it"
#[rt::test(paused)]
async fn a_temporary_box_is_its_own_chats_alone() {
    let temporary = |id: &str, owner: &str| StoredBox {
        id: id.into(),
        purpose: "temporary".into(),
        project: Some(None),
        thread_id: Some(Some(owner.into())),
        ..stored_box()
    };
    let w = lend_world(|record| *record = temporary(BOX, "owner")).await;
    w.add_account(BoxLendAgent::Claude, CLAUDE, "ana@example.com", NOW + 8 * HOUR);
    w.store.insert(temporary("box-2", "someone-else")).await.unwrap();
    let server = app(&w).await;
    let box_ = account_lend_routes::box_(BOX);
    let owner = chat("owner", Some(""));

    assert_eq!(call(&server, "POST", &box_, Some(&chat("not-the-owner", Some(""))), Some(lend())).await.status_code, 404);
    let lent = call(&server, "POST", &box_, Some(&owner), Some(lend())).await;
    assert_eq!(lent.status_code, 200);
    assert_eq!(call(&server, "POST", &account_lend_routes::box_("box-2"), Some(&owner), Some(lend())).await.status_code, 404);

    let lend_id = lent.json().unwrap()["lent"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(call(&server, "DELETE", &account_lend_routes::lend(BOX, &lend_id), None, None).await.status_code, 200);
    assert_eq!(w.read_vm(&w.vm_path(BoxLendAgent::Claude, CLAUDE)).await, None);
}

/// "until the service exists the routes say so"
#[rt::test(paused)]
async fn until_the_service_exists_the_routes_say_so() {
    let server = Fastify::default();
    register_account_lend_routes(&server, Rc::new(|| None));
    server.ready().await.unwrap();
    let response = call(&server, "GET", account_lend_routes::ALL, None, None).await;
    assert_eq!(response.status_code, 503);
    assert_eq!(response.json().unwrap()["code"], "BOXES_DISABLED");
}
