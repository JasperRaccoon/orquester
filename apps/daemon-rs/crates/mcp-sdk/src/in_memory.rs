//! Port of `@modelcontextprotocol/sdk/inMemory.js`: a client and a server in one process.
use crate::shared::transport::{Callbacks, MessageExtraInfo, Transport, TransportSendOptions};
use crate::types::JSONRPCMessage;
use async_trait::async_trait;
use rt::{Error, Result};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// One end of a pair. What it is sent before the other end starts waits there.
#[derive(Default)]
pub struct InMemoryTransport {
    callbacks: Callbacks,
    other: RefCell<Option<Rc<InMemoryTransport>>>,
    queue: RefCell<VecDeque<(JSONRPCMessage, MessageExtraInfo)>>,
}
impl InMemoryTransport {
    /// `[client, server]`, each the other's other end.
    pub fn create_linked_pair() -> (Rc<Self>, Rc<Self>) {
        let (client, server) = (Rc::new(Self::default()), Rc::new(Self::default()));
        *client.other.borrow_mut() = Some(server.clone());
        *server.other.borrow_mut() = Some(client.clone());
        (client, server)
    }
}
#[async_trait(?Send)]
impl Transport for InMemoryTransport {
    async fn start(&self) -> Result<()> {
        loop {
            let next = self.queue.borrow_mut().pop_front();
            let Some((message, extra)) = next else { return Ok(()) };
            self.callbacks.onmessage(message, extra);
        }
    }
    async fn send(&self, message: JSONRPCMessage, options: TransportSendOptions) -> Result<()> {
        let other = self.other.borrow().clone().ok_or_else(|| Error::new("Not connected"))?;
        let extra = MessageExtraInfo { auth_info: options.auth_info, ..MessageExtraInfo::default() };
        if other.callbacks.listens() {
            other.callbacks.onmessage(message, extra);
        } else {
            other.queue.borrow_mut().push_back((message, extra));
        }
        Ok(())
    }
    /// The end that closes hears of it twice, as in the SDK: once from the other end, once of its own.
    async fn close(&self) -> Result<()> {
        let other = self.other.take();
        if let Some(other) = other {
            other.close().await?;
        }
        self.callbacks.onclose();
        Ok(())
    }
    fn callbacks(&self) -> &Callbacks {
        &self.callbacks
    }
}
