//! What more than one of these tests uses.
use claude_sdk::SdkMcpInstance;
use mcp_sdk::client::Client;
use mcp_sdk::in_memory::InMemoryTransport;
use mcp_sdk::types::Implementation;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterLogger, LogDetail};
use std::cell::RefCell;
use std::rc::Rc;

/// A client of an in-process SDK server, standing in for the CLI.
pub async fn connect_in_process(instance: &Rc<dyn SdkMcpInstance>) -> Rc<Client> {
    let (client_side, server_side) = InMemoryTransport::create_linked_pair();
    instance.clone().connect(server_side).await.unwrap();
    let client = Client::new(Implementation::new("claude-cli-stand-in", "0"), Default::default());
    client.connect(client_side).await.unwrap();
    client
}

/// The adapter's logger: keeps every `debug` message, in order, and drops the rest.
#[derive(Default)]
pub struct DebugLines(pub RefCell<Vec<String>>);
impl AdapterLogger for DebugLines {
    fn debug(&self, message: &str, _detail: Option<LogDetail<'_>>) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn info(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn warn(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
    fn error(&self, _message: &str, _detail: Option<LogDetail<'_>>) {}
}
