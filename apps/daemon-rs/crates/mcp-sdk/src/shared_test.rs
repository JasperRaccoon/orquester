use crate::client::{Client, ClientOptions};
use crate::in_memory::InMemoryTransport;
use crate::shared::stdio::{ReadBuffer, serialize_message};
use crate::shared::tool_name_validation::validate_tool_name;
use crate::testing::{error_json, golden, make_server};
use crate::types::*;
use rt::json::Value;
use serde_json::json;
use std::rc::Rc;

#[test]
fn tool_names_are_judged_as_in_the_sdk() {
    for case in golden("shared")["names"].as_array().unwrap() {
        let name = case[0].as_str().unwrap();
        let got = validate_tool_name(name);
        assert_eq!(json!({ "isValid": got.is_valid, "warnings": got.warnings }), case[1], "{name}");
    }
}

#[test]
fn messages_are_read_from_a_pipe_however_it_is_cut() {
    let golden = golden("shared");
    let bytes = rt::base64::decode(golden["bytes"].as_str().unwrap());
    for pipe in golden["pipes"].as_array().unwrap() {
        let (buffer, mut read) = (ReadBuffer::new(), vec![]);
        for chunk in bytes.chunks(pipe["size"].as_u64().unwrap() as usize) {
            buffer.append(chunk);
            loop {
                match buffer.read_message() {
                    Ok(None) => break,
                    Ok(Some(m)) => read.push(Value::String(serialize_message(&m))),
                    Err(e) => read.push(error_json(&e)),
                }
            }
        }
        assert_eq!(json!(read), pipe["read"], "{}", pipe["size"]);
    }
}

/// Handlers may hold a `Weak` of their server: it is there while its transport is, and no longer.
#[rt::test]
async fn a_server_lives_as_long_as_its_transport() {
    let (ours, theirs) = InMemoryTransport::create_linked_pair();
    let client = Client::new(Implementation::new("c", "1"), ClientOptions::default());
    let server = {
        let server = make_server(|_| {});
        server.connect(theirs).await.unwrap();
        Rc::downgrade(&server)
    };
    client.connect(ours).await.unwrap();
    assert!(server.upgrade().is_some_and(|s| s.is_connected()));
    assert_eq!(client.call_tool("change", json!({ "what": "x" })).await.unwrap().content[0].as_text(), Some("x"));
    client.close().await.unwrap();
    crate::testing::settle().await;
    assert!(server.upgrade().is_none());
    let client_gone = Rc::downgrade(&client);
    drop(client);
    assert!(client_gone.upgrade().is_none());
}
