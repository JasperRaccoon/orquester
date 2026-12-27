//! A `BoxHub` double that keeps the handlers registered on it (the TS tests' `{ handle, handleChannel }`).
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxChannelKind, BoxForwardSpec};
use orq_boxes_1::boxes::contracts::{
    BoxChannelHandler, BoxConnection, BoxForwardOutcome, BoxHub, BoxRawRequestHandler, BoxSetForwardsOptions, BoxWaitConnectedOptions,
};
use rt::events::{Emitter, Subscription};
use rt::{Error, Result};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Default)]
pub struct HandlerHub {
    requests: RefCell<HashMap<String, BoxRawRequestHandler>>,
    channels: RefCell<HashMap<&'static str, BoxChannelHandler>>,
}
impl HandlerHub {
    pub fn request(&self, method: &str) -> BoxRawRequestHandler {
        self.requests.borrow()[method].clone()
    }
    pub fn channel(&self, kind: BoxChannelKind) -> BoxChannelHandler {
        self.channels.borrow()[kind.as_str()].clone()
    }
}
fn not_modelled<T>() -> Result<T> {
    Err(Error::new("not modelled by the handler hub"))
}
#[async_trait(?Send)]
impl BoxHub for HandlerHub {
    fn get(&self, _box_id: &str) -> Option<Rc<dyn BoxConnection>> {
        None
    }
    async fn wait_connected(&self, _box_id: &str, _options: BoxWaitConnectedOptions) -> Result<Rc<dyn BoxConnection>> {
        not_modelled()
    }
    async fn issue_bootstrap_token(&self, _box_id: &str, _ttl_ms: i64) -> Result<String> {
        not_modelled()
    }
    async fn revoke(&self, _box_id: &str) -> Result<()> {
        not_modelled()
    }
    async fn set_forwards(&self, _box_id: &str, _forwards: Vec<BoxForwardSpec>, _options: BoxSetForwardsOptions) -> Result<Vec<BoxForwardOutcome>> {
        not_modelled()
    }
    fn handle_raw(&self, method: &str, handler: BoxRawRequestHandler) {
        self.requests.borrow_mut().insert(method.to_owned(), handler);
    }
    fn handle_channel(&self, kind: BoxChannelKind, handler: BoxChannelHandler) {
        self.channels.borrow_mut().insert(kind.as_str(), handler);
    }
    fn on_connection_change(&self, _listener: Rc<dyn Fn(&str, bool)>) -> Subscription {
        Emitter::<()>::new().on(|()| {})
    }
}
