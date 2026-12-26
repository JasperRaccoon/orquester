//! `cdp/WebWorker.ts`: a dedicated worker of a page. What it logs, throws and requests is the page's too.
use crate::connection::{CDPSession, CdpCDPSession};
use crate::console_message::handles;
use crate::events::once;
use crate::isolated_world::{Environment, ExecutionContext, IsolatedWorld};
use crate::page::CdpPage;
use crate::util::TimeoutSettings;
use serde_json::Value;
use std::rc::{Rc, Weak};

/// `WebWorker`.
pub struct WebWorker {
    url: String,
    client: Rc<CdpCDPSession>,
    world: Rc<IsolatedWorld>,
    page: Weak<CdpPage>,
}
impl WebWorker {
    pub(crate) fn new(client: &Rc<CdpCDPSession>, url: String, page: &Rc<CdpPage>) -> Rc<Self> {
        let worker = Rc::new_cyclic(|this| Self {
            url,
            client: client.clone(),
            world: IsolatedWorld::new(Environment::Worker(this.clone()), Rc::<TimeoutSettings>::default()),
            page: Rc::downgrade(page),
        });
        let w = Rc::downgrade(&worker);
        client.events().once("Runtime.executionContextCreated", move |event| {
            if let Some(w) = w.upgrade() {
                let context = event.get("context").unwrap_or(&Value::Null);
                w.world.set_context(ExecutionContext::new(&w.client, context, &w.world));
            }
        });
        let p = worker.page.clone();
        client.events().on("Runtime.exceptionThrown", move |event| {
            if let Some(p) = p.upgrade() {
                p.on_exception(event);
            }
        });
        let w = Rc::downgrade(&worker);
        once(&client.events().disconnected, move |_| {
            if let Some(w) = w.upgrade() {
                w.world.dispose();
            }
        });
        let (network, c) = (page.frame_manager().network.clone(), client.clone());
        rt::spawn(async move { network.add_client(&c).await }).detach();
        client.call("Runtime.enable", Value::Null).detach();
        worker
    }
    /// `worker.url()`.
    pub fn url(&self) -> String {
        self.url.clone()
    }
    pub(crate) fn client(&self) -> Rc<CdpCDPSession> {
        self.client.clone()
    }
    pub(crate) fn on_console_api(&self, event: &Value) {
        if let Some(page) = self.page.upgrade() {
            page.tell_console(event, handles(&self.world, event));
        }
    }
}
