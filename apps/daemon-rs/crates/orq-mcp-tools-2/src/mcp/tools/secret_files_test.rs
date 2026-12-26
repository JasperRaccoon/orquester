use super::super::direct_testing::{Rig, reply, section, tool};
use super::secret_files_family;
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_catalog_1::mcp::catalog::contract::ToolCaller;
use rt::json;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

const REPO: &str = "github.com/acme/api";
const PLANTED: &str = "sk-live-PLANTED";

fn vault(root: &str, clones: Value) -> Value {
    let files = [".env", "config/creds.json", "web/.env.local"].map(|path| {
        json!({ "path": path, "version": format!("v1-{path}"), "updatedAt": "2026-10-19", "updatedBy": { "kind": "agent", "threadId": "t9", "projectName": "api-2" }, "content": PLANTED })
    });
    let clones = clones.as_object().unwrap().iter().map(|(name, files)| {
        let files = files.as_object().unwrap().iter().map(|(path, state)| json!({ "path": path, "state": state, "contentToken": format!("listed-{name}-{path}") }));
        json!({ "projectPath": format!("{root}/acme/{name}"), "projectName": name, "files": files.collect::<Vec<_>>(), "needsAttention": name != "api-2" })
    });
    json!({
        "workspace": "acme", "repoKey": REPO, "fileCount": 3, "clonesNeedingAttention": 1, "newCandidates": 1, "updatedAt": "2026-10-19", "files": files,
        "excluded": [], "candidates": [".env.test"], "clones": clones.collect::<Vec<_>>()
    })
}

struct Files {
    rig: Rig,
    /// The version token of `.env`'s copy, as the compare route answers it.
    token: Rc<RefCell<String>>,
}

fn files(enabled: bool) -> Files {
    let rig = Rig::new(&["acme/api", "acme/api-2", "acme/plain"]);
    let before = json!({
        "api": { ".env": "modified", "config/creds.json": "modified", "web/.env.local": "synced" },
        "api-2": { ".env": "synced", "config/creds.json": "outdated", "web/.env.local": "synced" },
        "api-3": { ".env": "modified", "config/creds.json": "missing", "web/.env.local": "refused" }
    });
    let after = json!({ "api": { ".env": "synced", "config/creds.json": "synced" }, "api-2": { ".env": "synced", "config/creds.json": "synced" }, "api-3": { ".env": "modified" } });
    let projects = json!([{ "name": "api", "repoKey": REPO, "repoName": "acme/api" }, { "name": "api-2", "repoKey": REPO }, { "name": "plain" }]);
    let token = Rc::new(RefCell::new("tok-1".to_owned()));
    let answered = token.clone();
    rig.api
        .on(DaemonMethod::Get, "/api/workspaces/acme/projects", reply(200, projects))
        .on(DaemonMethod::Get, "/api/plugins", reply(200, json!({ "plugins": [{ "id": "secret-files", "enabled": enabled }] })))
        .on(DaemonMethod::Get, "/api/secret-files/vault", reply(200, json!({ "vault": vault(&rig.root, before) })))
        .on(DaemonMethod::Post, "/api/secret-files/push", reply(200, json!({ "vault": vault(&rig.root, after) })))
        .on_fn(DaemonMethod::Get, "/api/secret-files/compare", move |call| {
            Ok(reply(200, if call.query.as_ref().unwrap()["path"] == ".env" {
                let keys = json!([{ "key": "API_TOKEN", "change": "changed", "value": PLANTED }, { "key": "NEW", "change": "added" }, { "key": "OLD", "change": "removed" }, { "key": "PORT", "change": "same" }]);
                json!({ "compare": { "format": "env", "keys": keys }, "contentToken": *answered.borrow() })
            } else {
                json!({ "compare": { "format": "lines", "linesAdded": 3, "linesRemoved": 1 } })
            }))
        });
    Files { rig, token }
}

#[rt::test]
async fn the_status_names_files_states_and_variables_never_a_value() {
    let (Files { rig, .. }, status) = (files(true), tool(secret_files_family(), "secret_files_status"));
    let result = rig.call(&status, json!({}), rig.chat("acme/api").into()).await.unwrap().result;
    assert!(!json::stringify(&result).contains(PLANTED));
    assert_eq!((&result["project"], &result["repoName"], &result["pluginEnabled"]), (&json!("acme/api"), &json!("acme/api"), &json!(true)));
    assert_eq!(result["vault"]["files"][0]["updatedBy"], json!({ "kind": "agent", "threadId": "t9", "fromProject": "acme/api-2" }));
    assert_eq!(result["clones"].as_array().unwrap().iter().map(|clone| clone["current"] == true).collect::<Vec<_>>(), [true, false, false]);
    assert_eq!(result["compare"]["files"], json!([
        { "path": ".env", "state": "modified", "compare": { "format": "env", "added": ["NEW"], "removed": ["OLD"], "changed": ["API_TOKEN"], "unchanged": 1 } },
        { "path": "config/creds.json", "state": "modified", "compare": { "format": "lines", "linesAdded": 3, "linesRemoved": 1 } }
    ]));
    assert_eq!(rig.refused(&status, json!({}), ToolCaller::External).await.0, "INVALID_ARGUMENT");

    let off = files(false).rig;
    let plain = off.call(&status, json!({ "project": "acme/plain" }), ToolCaller::External).await.unwrap().result;
    assert_eq!(plain["vault"], Value::Null);
    assert_eq!(
        plain["note"],
        "acme/plain has no git origin remote, so it belongs to no repo and has no secret-files vault. The Secret files plugin is off: the user turns it on in Settings → Plugins."
    );
}

#[rt::test]
async fn a_push_sends_what_its_card_showed() {
    let (Files { rig, .. }, push) = (files(true), tool(secret_files_family(), "push_secret_files"));
    let pushed = rig.call(&push, json!({}), rig.chat("acme/api").into()).await.unwrap();
    let card = pushed.card.unwrap();
    assert_eq!(card.title, "Claude wants to push 2 secret files from acme/api to the acme/api vault");
    let variables = section(&card.sections, ".env — variables vs the vault (names only; 1 unchanged)");
    assert_eq!(variables["items"].as_array().unwrap().iter().map(|item| item["change"].as_str().unwrap()).collect::<Vec<_>>(), ["added", "removed", "changed"]);
    let updated = json!([
        { "label": "acme/api-2", "value": ".env (overwritten), config/creds.json (outdated, updated)" }, { "label": "acme/api-3", "value": "config/creds.json (added)" }
    ]);
    assert_eq!(section(&card.sections, "Clones that will be updated")["rows"], updated);
    assert_eq!(section(&card.sections, "Clones left flagged")["text"], "acme/api-3: .env (modified)");
    assert_eq!(json::stringify(&card.pins), json::stringify(&json!({
        "files": "[\".env\",\"config/creds.json\"]", "vault:.env": "v1-.env", "vault:config/creds.json": "v1-config/creds.json",
        "compare:.env": "{\"format\":\"env\",\"added\":[\"NEW\"],\"removed\":[\"OLD\"],\"changed\":[\"API_TOKEN\"],\"unchanged\":1}",
        "compare:config/creds.json": "{\"format\":\"lines\",\"linesAdded\":3,\"linesRemoved\":1}",
        "content:.env": "tok-1", "content:config/creds.json": "listed-api-config/creds.json"
    })));
    assert_eq!(pushed.scope.projects, ["api", "api-2", "api-3"].map(|name| format!("{}/acme/{name}", rig.root)));
    let body = rig.api.calls.borrow().last().unwrap().body.clone().unwrap();
    assert_eq!(body["expect"], json!({ ".env": "tok-1", "config/creds.json": "listed-api-config/creds.json" }));
    assert_eq!(pushed.result, json!({
        "pushed": [".env", "config/creds.json"], "project": "acme/api", "repoKey": REPO,
        "updatedClones": [{ "project": "acme/api-2", "files": [".env", "config/creds.json"] }],
        "stillFlagged": [{ "project": "acme/api-3", "files": [{ "path": ".env", "state": "modified" }] }],
        "sourceStates": [{ "path": ".env", "state": "synced" }, { "path": "config/creds.json", "state": "synced" }]
    }));
}

#[rt::test]
async fn a_push_is_refused_before_a_card_and_when_a_copy_moved() {
    let push = tool(secret_files_family(), "push_secret_files");
    let Files { rig, token } = files(true);
    let chat = || rig.chat("acme/api").into();
    assert_eq!(rig.refused(&push, json!({ "files": ["web/.env.local"] }), chat()).await.0, "NOTHING_TO_PUSH");
    let (code, message) = rig.refused(&push, json!({ "files": [".env", "nope/.env"] }), chat()).await;
    assert_eq!((code.as_str(), message.as_str()), ("FILE_NOT_MANAGED", "Not managed by the vault: \"nope/.env\". secret_files_status lists its files."));
    assert_eq!(rig.refused(&push, json!({}), rig.chat("acme/plain").into()).await.0, "VAULT_NOT_FOUND");
    let off = files(false).rig;
    assert_eq!(off.refused(&push, json!({}), off.chat("acme/api").into()).await.0, "SECRET_FILES_DISABLED");

    let named = rig.call(&push, json!({ "files": [".env", "web/.env.local"] }), chat()).await.unwrap().result;
    assert_eq!(named["notPushed"], json!([{ "path": "web/.env.local", "state": "synced" }]));
    rig.api.calls.take();
    let stale = rig.call_after(&push, json!({}), chat(), || *token.borrow_mut() = "tok-2".to_owned()).await.unwrap_err();
    assert_eq!(stale.code(), Some("PREVIEW_STALE"));
    assert!(rig.api.calls.borrow().iter().all(|call| call.method == DaemonMethod::Get), "nothing was pushed");
}
