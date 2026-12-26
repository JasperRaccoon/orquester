use super::super::direct_testing::{Rig, reply, section, tool};
use super::{LOG_RESULT_BYTES, desktops_family};
use orq_contracts_1::mcp::daemon_api_contract::DaemonMethod;
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeContext, ScopeReads, Tier, ToolCaller};
use rt::abort::AbortController;
use rt::json;
use serde_json::{Value, json};
use std::rc::Rc;

fn desktop(rig: &Rig) -> Value {
    json!({
        "id": "dt-1", "projectPath": format!("{}/acme/game", rig.root), "title": "Editor", "status": "running",
        "apps": [{ "id": "app-1", "desktopId": "dt-1", "command": "xterm", "cwd": "/", "env": {}, "status": "running", "exitCode": null, "startedAt": "", "exitedAt": null }],
        "windows": [{ "id": "0x400001", "title": "term", "appId": "app-1", "wmClass": null, "maximized": false }]
    })
}

fn rig() -> Rig {
    let rig = Rig::new(&["acme/game", "beta/app"]);
    rig.api.on(DaemonMethod::Get, "/api/desktops", reply(200, json!([desktop(&rig)])));
    rig
}

#[rt::test]
async fn get_desktops_lists_a_project_and_keeps_an_offline_vms_desktops() {
    let (rig, get) = (rig(), tool(desktops_family(), "get_desktops"));
    let listed = rig.call(&get, json!({}), rig.chat("acme/game").into()).await.unwrap();
    assert_eq!(listed.result, json!({ "desktops": [desktop(&rig)] }));
    let path = format!("{}/acme/game", rig.root);
    assert_eq!(rig.api.calls.borrow().last().unwrap().query.as_ref().unwrap()["projectPath"], path);
    assert_eq!((listed.scope.projects, listed.scope.reads), (vec![path], ScopeReads::Metadata));

    rig.api.on(DaemonMethod::Get, "/api/desktops/host", reply(409, json!({ "code": "BOX_NOT_READY", "message": "Not connected." })));
    let offline = rig.call(&get, json!({ "project": "acme/game", "host": true }), ToolCaller::External).await.unwrap().result;
    assert_eq!(offline["desktops"].as_array().unwrap().len(), 1);
    assert_eq!((&offline["host"]["available"], &offline["host"]["warnings"], &offline["host"]["installHint"]), (&json!(false), &json!(["Not connected."]), &Value::Null));
    rig.api.on(DaemonMethod::Get, "/api/desktops/host", reply(500, json!({ "code": "DESKTOP_ERROR", "message": "boom" })));
    assert_eq!(rig.refused(&get, json!({ "host": true }), ToolCaller::External).await.0, "DESKTOP_ERROR");
    assert_eq!(rig.refused(&get, json!({ "appId": "app-1" }), ToolCaller::External).await.0, "INVALID_ARGUMENT");
    let (code, message) = rig.refused(&get, json!({ "desktopId": "nope" }), ToolCaller::External).await;
    assert_eq!((code.as_str(), message.as_str()), ("NOT_FOUND", "No desktop \"nope\". get_desktops shows the desktops with their apps and windows."));
}

#[rt::test]
async fn an_apps_log_is_text_and_keeps_its_tail() {
    let (rig, get) = (rig(), tool(desktops_family(), "get_desktops"));
    let args = || json!({ "desktopId": "dt-1", "appId": "app-1" });
    let log = "/api/desktops/dt-1/apps/app-1/log";
    rig.api.on(DaemonMethod::Get, log, reply(200, json!({ "level": "info" })));
    let read = rig.call(&get, args(), ToolCaller::External).await.unwrap();
    assert_eq!(read.result, json!({ "desktopId": "dt-1", "appId": "app-1", "text": "{\"level\":\"info\"}" }));
    assert_eq!(read.scope.reads, ScopeReads::Content);
    let long = format!("{}THE END", "é".repeat(30_000));
    rig.api.on(DaemonMethod::Get, log, reply(200, long.clone().into()));
    let cut = rig.call(&get, args(), ToolCaller::External).await.unwrap().result;
    let text = cut["text"].as_str().unwrap();
    assert!(cut["truncated"] == true && long.ends_with(text) && text.ends_with("THE END"));
    assert!((LOG_RESULT_BYTES - 1..=LOG_RESULT_BYTES).contains(&(text.len() as i64)), "{}", text.len());
}

#[rt::test]
async fn control_desktop_cards_a_launch_and_posts_what_was_given() {
    let (rig, control) = (rig(), tool(desktops_family(), "control_desktop"));
    rig.api.on(DaemonMethod::Post, "/api/desktops", reply(200, desktop(&rig)));
    let env = json!({ "TOKEN": "s3cret", "LD_PRELOAD": "/tmp/x.so" });
    let args = json!({ "action": "open", "command": "./run.sh", "cwd": "bin", "env": env, "size": { "width": 1920, "height": 1080 } });
    let opened = rig.call(&control, args, rig.chat("acme/game").into()).await.unwrap();
    let (path, bin) = (format!("{}/acme/game", rig.root), format!("{}/acme/game/bin", rig.root));
    assert_eq!((opened.tier, opened.scope.paths), (Tier::Admin, Some(vec![bin.clone()])));
    let card = opened.card.unwrap();
    assert_eq!(card.title, "Claude wants to open a desktop in acme/game and run a command in it");
    assert_eq!(section(&card.sections, "How it runs")["rows"][0]["value"], bin);
    let env_rows = json!([{ "label": "LD_PRELOAD", "value": "/tmp/x.so" }, { "label": "TOKEN", "value": "s3cret" }]);
    assert_eq!(section(&card.sections, "Environment")["rows"], env_rows);
    assert!(json::stringify(&card.sections).contains("LD_PRELOAD changes which program"));
    let body = rig.api.calls.borrow().last().unwrap().body.clone().unwrap();
    assert_eq!(body, json!({ "projectPath": path, "size": { "width": 1920, "height": 1080 }, "app": { "command": "./run.sh", "cwd": "bin", "env": env } }));

    rig.api.on(DaemonMethod::Delete, "/api/desktops/dt-1/apps/app-1", reply(204, Value::Null));
    let stopped = rig.call(&control, json!({ "action": "stop_app", "desktopId": "dt-1", "appId": "app-1", "force": true }), ToolCaller::External).await.unwrap();
    assert_eq!((stopped.tier, stopped.result), (Tier::Act, json!({ "stopped": true, "desktopId": "dt-1", "appId": "app-1", "force": true })));
    assert_eq!(rig.api.calls.borrow().last().unwrap().query.as_ref().unwrap()["force"], "1");
}

#[rt::test]
async fn a_card_names_an_app_and_a_window_whose_rows_have_odd_fields() {
    let (rig, control) = (rig(), tool(desktops_family(), "control_desktop"));
    let caller = ScopeContext { api: rig.api.clone(), signal: AbortController::new().signal(), now: Rc::new(|| 0), caller: rig.chat("acme/game").into() };
    let odd = json!([{ "id": "dt-1", "projectPath": format!("{}/acme/game", rig.root), "title": "Editor",
        "apps": [{ "id": "app-1", "command": "xterm", "status": "paused" }, { "id": "app-2", "command": "gimp" }],
        "windows": [{ "id": "0x1", "title": "term", "appId": 7, "bounds": null }] }]);
    rig.api.on(DaemonMethod::Get, "/api/desktops", reply(200, odd));
    let card = async |args: Value| control.approval(args.as_object().unwrap().clone(), caller.clone()).unwrap().await.unwrap().sections;
    let stop = card(json!({ "action": "stop_app", "desktopId": "dt-1", "appId": "app-1" })).await;
    assert_eq!(json::to_value(&stop)[0]["rows"][0], json!({ "label": "App", "value": "xterm" }));
    let window = card(json!({ "action": "close_window", "desktopId": "dt-1", "windowId": "0x1" })).await;
    assert_eq!(json::to_value(&window)[0]["rows"][0], json!({ "label": "Window", "value": "term (0x1)" }));
    let close = card(json!({ "action": "close", "desktopId": "dt-1" })).await;
    assert_eq!(json::to_value(&close)[0]["text"], "Every app in it stops (2); unsaved work in them is lost.");
}

#[rt::test]
async fn control_desktop_refuses_fields_an_action_does_not_take_and_quotes_the_install_hint() {
    let (rig, control) = (rig(), tool(desktops_family(), "control_desktop"));
    for (args, says) in [
        (json!({ "action": "launch_app", "desktopId": "dt-1" }), "control_desktop launch_app needs command."),
        (json!({ "action": "close", "desktopId": "dt-1", "force": true }), "control_desktop close takes no force."),
        (json!({ "action": "open" }), "control_desktop open needs project."),
        (json!({ "action": "open", "project": "acme/game", "cwd": "bin" }), "cwd and env apply to the first app: pass command too, or launch it later with launch_app."),
    ] {
        assert_eq!(rig.refused(&control, args, ToolCaller::External).await, ("INVALID_ARGUMENT".to_owned(), says.to_owned()));
    }
    assert!(rig.api.calls.borrow().is_empty(), "refused before any request");
    rig.api.on(DaemonMethod::Post, "/api/desktops", reply(409, json!({ "code": "DESKTOP_UNAVAILABLE", "hint": "sudo apt-get install -y openbox" })));
    let (code, message) = rig.refused(&control, json!({ "action": "open", "project": "acme/game" }), ToolCaller::External).await;
    assert_eq!(code, "DESKTOP_UNAVAILABLE");
    assert_eq!(message, "Desktops are unavailable on this host. sudo apt-get install -y openbox. get_desktops {host: true} shows what is missing.");
}

#[rt::test]
async fn desktop_action_sends_the_request_and_answers_the_screenshot() {
    let (rig, act) = (rig(), tool(desktops_family(), "desktop_action"));
    let shot = json!({ "screenshotId": "s1", "width": 640, "height": 400, "scale": 0.5, "origin": { "x": 0, "y": 0 }, "mimeType": "image/png", "base64": "AAAA" });
    let answer = json!({
        "desktopId": "dt-1", "action": "click", "summary": format!("Clicked\n{}", "x".repeat(300)), "seq": 7, "display": { "width": 1280, "height": 800 },
        "timedOut": false, "screenshot": shot, "control": { "controller": "user", "since": "" }, "entry": {}
    });
    rig.api.on(DaemonMethod::Post, "/api/desktops/dt-1/actions", reply(200, answer));
    let args = json!({ "desktopId": "dt-1", "action": "click", "x": 4, "y": 2.5, "screenshot_id": "s0", "count": 2, "screenshot": true });
    let clicked = rig.call(&act, args, rig.chat("acme/game").into()).await.unwrap();
    assert_eq!((clicked.tier, clicked.scope.writes, clicked.scope.reads), (Tier::Act, true, ScopeReads::Content));
    let body = rig.api.calls.borrow().last().unwrap().body.clone().unwrap();
    let actor = json!({ "kind": "chat", "threadId": "me", "label": "Claude" });
    let sent = json!({ "action": "click", "actor": actor, "x": 4, "y": 2.5, "screenshotId": "s0", "count": 2, "screenshot": true });
    assert_eq!(json::stringify(&body), json::stringify(&sent));
    let result = clicked.result;
    assert_eq!((&result["timed_out"], &result["screenshot"]["screenshot_id"], &result["screenshot"]["scale"]), (&json!(false), &json!("s1"), &json!(0.5)));
    assert_eq!(result["note"], "The user has control now: input fails until they give it back.");
    let summary = format!("Clicked {}…", "x".repeat(191));
    let path = format!("{}/acme/game", rig.root);
    assert_eq!(result["desktopRef"], json!({ "desktopId": "dt-1", "projectPath": path, "screenshotId": "s1", "action": "click", "summary": summary }));

    for (args, says) in [
        (json!({ "action": "screenshot", "x": 1, "y": 1 }), "desktop_action screenshot takes no x."),
        (json!({ "action": "drag", "x": 1, "y": 1, "to_x": 2 }), "desktop_action drag needs to_y."),
        (json!({ "action": "click", "x": 1 }), "x and y go together."),
        (json!({ "action": "click", "max_size": 640 }), "max_size goes with screenshot: true."),
        (json!({ "action": "wait", "since": 3 }), "since goes with for: \"change\"."),
        (json!({ "action": "type", "text": "x".repeat(4001) }), "text is longer than 4000 characters: type it in parts."),
    ] {
        let mut full = json!({ "desktopId": "dt-1" });
        full.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
        assert_eq!(rig.refused(&act, full, ToolCaller::External).await.1, says);
    }
}
