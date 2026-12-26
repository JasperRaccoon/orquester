//! The server both sides of the differential tests talk to; its twin is `tests/oracle/tools.mjs`.
use crate::server::ServerOptions;
use crate::server::mcp::{McpServer, RegisteredTool, ToolConfig, ToolUpdates, tool_callback};
use crate::types::*;
use rt::json::{self, Value, stringify};
use rt::{Deferred, Error, Result};
use serde_json::json;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use zod::mcp::object_from_shape;
use zod::{Schema, z};

pub fn golden(name: &str) -> Value {
    let file = format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"));
    json::parse(&std::fs::read_to_string(&file).expect(&file)).expect(&file)
}
/// Everything that can happen without time going by, does.
pub async fn settle() {
    rt::promise::after_microtasks(200).await;
}
pub fn error_json(e: &Error) -> Value {
    let mut v = json!({ "name": e.name(), "message": e.message() });
    for key in ["code", "data"] {
        if let Some(value) = e.prop(key) {
            v[key] = value.clone();
        }
    }
    // A `DOMException` has a number, 20.
    if let Some(code) = e.code().filter(|_| e.name() != "AbortError") {
        v["code"] = code.into();
    }
    v
}
/// An object schema of a shape.
pub fn shape<const N: usize>(fields: [(&str, Schema); N]) -> Option<Schema> {
    Some(object_from_shape(&fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect()))
}
fn annotations(v: Value) -> Option<ToolAnnotations> {
    Some(json::from_value(v).unwrap())
}
fn meta(v: Value) -> Option<Meta> {
    v.as_object().cloned()
}
fn text(v: impl Into<Value>) -> Value {
    let text = match v.into() {
        Value::String(s) => s,
        v => stringify(&v),
    };
    json!({ "content": [{ "type": "text", "text": text }] })
}
type Tools = Rc<RefCell<HashMap<&'static str, Rc<RegisteredTool>>>>;
fn described(description: &str, input_schema: Option<Schema>) -> ToolConfig {
    ToolConfig { description: Some(description.into()), input_schema, ..ToolConfig::default() }
}
fn takes(input_schema: Option<Schema>) -> ToolConfig {
    ToolConfig { input_schema, ..ToolConfig::default() }
}

/// `note` hears what a client cannot see.
pub fn make_server(note: impl Fn(String) + 'static) -> Rc<McpServer> {
    let note = Rc::new(note);
    let options = ServerOptions {
        instructions: Some("Ask, ünd you shall\nreceive.".into()),
        capabilities: Some(json!({ "logging": {}, "resources": { "subscribe": true } })),
        ..ServerOptions::default()
    };
    let info = json!({ "name": "oracle", "title": "The Oracle", "version": "1.2.3", "websiteUrl": "https://example.com/" });
    let server = McpServer::new(json::from_value(info).unwrap(), options);
    let tools = Tools::default();
    let keep = |name: &'static str, tool: Result<Rc<RegisteredTool>>| tools.borrow_mut().insert(name, tool.unwrap());
    let echo = ToolConfig {
        title: Some("Echo".into()),
        description: Some("Gives back what it got.\n\n\"Quoted\" — ünïcode \u{2028} 😀".into()),
        input_schema: shape([
            ("text", z::string().min(1).describe("What to say")),
            ("count", z::number().int().min(1).max(5).optional()),
            ("kind", z::enum_(["a", "b"]).default("a").describe("Which")),
            ("list", z::array(z::object([("id", z::string()), ("at", z::union([z::string(), z::number()]).nullable())]).strict()).max(3).optional()),
            ("map", z::record(z::string(), z::boolean()).optional()),
            ("2", z::literal("two").optional()),
        ]),
        annotations: annotations(json!({ "title": "Echoes", "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false })),
        _meta: meta(json!({ "orquester/tier": "read", "n": 1, "nested": { "b": [1, 2.5, null], "a": "x" } })),
        ..ToolConfig::default()
    };
    keep("echo", server.register_tool("echo", echo, |args, _| async move { Ok(text(args)) }));
    keep(
        "noargs",
        server.register_tool("noargs", described("Takes nothing", None), |_, extra| async move {
            Ok(text(json!({ "id": extra.request_id, "meta": extra._meta, "aborted": extra.signal.aborted() })))
        }),
    );
    keep("empty", server.register_tool("empty", takes(shape([])), |args, _| async move { Ok(text(args)) }));
    let strict = ToolConfig { annotations: annotations(json!({})), ..takes(Some(z::object([("path", z::string().min(1))]).strict())) };
    keep("strict", server.register_tool("strict", strict, |args, _| async move { Ok(text(args)) }));
    let union = z::discriminated_union("op", [z::object([("op", z::literal("x")), ("n", z::number())]), z::object([("op", z::literal("y"))])]);
    keep("union", server.register_tool("union", described("No object", Some(union)), |args, _| async move { Ok(text(args)) }));
    let output = ToolConfig { output_schema: shape([("n", z::number()), ("s", z::string().optional())]), ..takes(shape([("mode", z::string())])) };
    keep(
        "output",
        server.register_tool("output", output, |args, _| async move {
            Ok(match args["mode"].as_str().unwrap() {
                "good" => json!({ "content": text("ok")["content"], "structuredContent": { "n": 1, "s": "é", "extra": true } }),
                "bad" => json!({ "content": text("ok")["content"], "structuredContent": { "n": "1" } }),
                "error" => json!({ "content": text("no")["content"], "isError": true }),
                _ => text("none"),
            })
        }),
    );
    keep(
        "content",
        server.register_tool("content", ToolConfig::default(), |_, _| async move {
            Ok(json!({
                "content": [
                    { "type": "image", "data": "aGk=", "mimeType": "image/png" },
                    { "type": "resource_link", "name": "r", "uri": "file:///x", "description": "d" },
                    { "type": "resource", "resource": { "uri": "file:///y", "text": "t" }, "annotations": { "priority": 0.5 } },
                    { "type": "audio", "data": "", "mimeType": "audio/wav" }
                ],
                "_meta": { "took": 5 },
                "more": [1]
            }))
        }),
    );
    keep(
        "throws",
        server.register_tool("throws", takes(shape([("how", z::string())])), |args, _| async move {
            match args["how"].as_str().unwrap() {
                "mcp" => Err(McpError::new(-32001, "no such session").with_data(json!({ "id": 7 })).into()),
                "url" => {
                    let e = json!({ "mode": "url", "message": "Sign in", "url": "https://example.com/a", "elicitationId": "e1" });
                    Err(McpError::url_elicitation_required(vec![e], None).into())
                }
                "zod" => z::object([("a", z::string())]).parse(&json!({ "a": 1 })),
                "malformed" => Ok(json!({ "content": [{ "type": "text" }] })),
                "nothing" => Ok(json!({})),
                how => Err(Error::new(format!("bösum \"{how}\""))),
            }
        }),
    );
    let told = note.clone();
    keep(
        "wait",
        server.register_tool("wait", ToolConfig::default(), move |_, extra| {
            told("waiting".into());
            let (done, told) = (Deferred::new(), told.clone());
            let answer = done.promise();
            extra.signal.on_abort(move |reason| {
                told(format!("aborted: {reason}"));
                done.resolve(());
            });
            async move {
                answer.await;
                Ok(text("aborted"))
            }
        }),
    );
    keep(
        "progress",
        server.register_tool("progress", takes(shape([("steps", z::number())])), |args, extra| async move {
            let token = extra._meta.as_ref().and_then(|m| m.get("progressToken")).cloned().unwrap_or_else(|| 0.into());
            for i in 1..=args["steps"].as_i64().unwrap() {
                let params = json!({ "progressToken": token, "progress": i, "total": args["steps"], "message": format!("step {i}") });
                extra.send_notification(Notification::new("notifications/progress", params)).await?;
            }
            Ok(text("done"))
        }),
    );
    keep(
        "ask",
        server.register_tool("ask", ToolConfig::default(), |_, extra| async move {
            Ok(match extra.send_request(Request::new("roots/list", None), ListRootsResultSchema, Default::default()).await {
                Ok(roots) => text(roots),
                Err(e) => {
                    let code = e.prop("code").map_or("undefined".into(), Value::to_string);
                    text(format!("{code}: {}", e.message()))
                }
            })
        }),
    );
    let low = Rc::downgrade(&server);
    keep(
        "log",
        server.register_tool("log", takes(shape([("level", z::string()), ("session", z::string().optional())])), move |args, _| {
            let server = low.upgrade().unwrap();
            async move {
                let params = json!({ "level": args["level"], "logger": "l", "data": { "level": args["level"] } });
                server.send_logging_message(json::from_value(params)?, args["session"].as_str()).await?;
                Ok(text("logged"))
            }
        }),
    );
    let (all, low) = (Rc::downgrade(&tools), Rc::downgrade(&server));
    keep(
        "change",
        server.register_tool("change", takes(shape([("what", z::string())])), move |args, _| {
            let done = change(args["what"].as_str().unwrap(), &all, &low);
            async move { done.map(|()| text(args["what"].clone())) }
        }),
    );
    server
        .server
        .set_request_handler(ListResourcesRequestSchema, |request, _| async move {
            let cursor = json::get(&request, &["params", "cursor"]).cloned().unwrap_or_else(|| "start".into());
            Ok(json!({ "resources": [{ "name": "one", "uri": "file:///1" }], "nextCursor": cursor, "own": true }))
        })
        .unwrap();
    let (told, low) = (note.clone(), Rc::downgrade(&server));
    server.server.set_oninitialized(move || {
        // The tools live as long as this does.
        let _ = &tools;
        let server = &low.upgrade().unwrap().server;
        told(format!("initialized: {}", stringify(&json!([server.get_client_capabilities(), server.get_client_version()]))));
    });
    let told = note.clone();
    server.server.set_onerror(move |e| told(format!("error: {}", e.message())));
    server.server.set_onclose(move || note("closed".into()));
    server
}
fn change(what: &str, tools: &Weak<RefCell<HashMap<&'static str, Rc<RegisteredTool>>>>, server: &Weak<McpServer>) -> Result<()> {
    let (tools, server) = (tools.upgrade().unwrap(), server.upgrade().unwrap());
    let tool = |name: &str| tools.borrow()[name].clone();
    match what {
        "disable" => tool("echo").disable(),
        "enable" => tool("echo").enable(),
        "remove" => tool("empty").remove(),
        "rename" => tool("noargs").update(ToolUpdates { name: Some(Some("renamed".into())), title: Some("Renamed".into()), ..ToolUpdates::default() }),
        "schema" => tool("strict").update(ToolUpdates {
            params_schema: Some([("path".to_string(), z::string()), ("n".to_string(), z::number().optional())].into_iter().collect()),
            description: Some("now".into()),
            callback: Some(tool_callback(|args, _| async move { Ok(text(json!({ "now": args }))) })),
            ..ToolUpdates::default()
        }),
        "add" => {
            let config = ToolConfig { title: Some("Added".into()), ..ToolConfig::default() };
            server.register_tool("added", config, |_, _| async { Ok(text("new")) })?;
        }
        "again" => {
            server.register_tool("echo", ToolConfig::default(), |_, _| async { Ok(text("never")) })?;
        }
        _ => {}
    }
    Ok(())
}
