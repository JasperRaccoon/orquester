//! The events of a session (`CDPSessionEvents`), by their protocol name.
use crate::connection::{CDPSession, CdpCDPSession, Connection};
use crate::Async;
use rt::events::{Emitter, Subscription};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// What a session tells: protocol events by name (`Page.screencastFrame`, with their `params`), and its own.
#[derive(Default)]
pub struct CDPSessionEvents {
    named: RefCell<HashMap<String, Emitter<Value>>>,
    /// `CDPSessionEvent.Disconnected`: the session or the whole connection closed.
    pub disconnected: Emitter<()>,
    /// `sessionattached`.
    pub sessionattached: Emitter<Rc<dyn CDPSession>>,
    /// `sessiondetached`.
    pub sessiondetached: Emitter<Rc<dyn CDPSession>>,
    pub(crate) swapped: Emitter<Rc<CdpCDPSession>>,
    pub(crate) ready: Emitter<Rc<CdpCDPSession>>,
}
impl CDPSessionEvents {
    fn emitter(&self, event: &str) -> Emitter<Value> {
        if let Some(e) = self.named.borrow().get(event) {
            return e.clone();
        }
        self.named.borrow_mut().entry(event.to_owned()).or_default().clone()
    }
    /// `cdp.on(event, (params) => …)`.
    pub fn on(&self, event: &str, f: impl Fn(&Value) + 'static) -> Subscription {
        self.emitter(event).on(f)
    }
    /// `cdp.once(event, (params) => …)`.
    pub fn once(&self, event: &str, f: impl Fn(&Value) + 'static) -> Subscription {
        once(&self.emitter(event), f)
    }
    /// `cdp.emit(event, params)`: true when someone listened.
    pub fn emit(&self, event: &str, params: &Value) -> bool {
        let emitter = self.named.borrow().get(event).cloned();
        emitter.is_some_and(|e| e.emit(params))
    }
    /// `cdp.listenerCount(event)`.
    pub fn listener_count(&self, event: &str) -> usize {
        self.named.borrow().get(event).map_or(0, Emitter::listener_count)
    }
    /// `cdp.removeAllListeners(event)`.
    pub fn remove_all_listeners(&self, event: &str) {
        if let Some(e) = self.named.borrow().get(event) {
            e.remove_all();
        }
    }
    /// Nothing is told here any more: lets go of the listeners, and of what they hold.
    pub(crate) fn clear(&self) {
        let named = self.named.take();
        named.values().for_each(Emitter::remove_all);
        self.disconnected.remove_all();
        self.sessionattached.remove_all();
        self.sessiondetached.remove_all();
        self.swapped.remove_all();
        self.ready.remove_all();
    }
}

/// puppeteer's `once`: the listener goes after it ran, not before.
pub(crate) fn once<E: 'static>(emitter: &Emitter<E>, f: impl Fn(&E) + 'static) -> Subscription {
    let slot: Rc<RefCell<Option<Subscription>>> = Rc::default();
    let own = slot.clone();
    let subscription = emitter.on(move |e| {
        f(e);
        let own = own.take();
        if let Some(s) = own {
            s.off();
        }
    });
    *slot.borrow_mut() = Some(subscription.clone());
    subscription
}

/// Listeners that go together (`DisposableStack`), when this is dropped.
#[derive(Default)]
pub(crate) struct Subscriptions(RefCell<Vec<Subscription>>);
impl Subscriptions {
    pub(crate) fn add(&self, s: Subscription) {
        self.0.borrow_mut().push(s);
    }
    pub(crate) fn dispose(&self) {
        self.0.take().iter().for_each(Subscription::off);
    }
}
impl Drop for Subscriptions {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// Where targets are attached to: the connection, or the session of the target above them.
#[derive(Clone)]
pub(crate) enum Channel {
    Connection(Rc<Connection>),
    Session(Rc<CdpCDPSession>),
}
impl Channel {
    pub(crate) fn events(&self) -> &CDPSessionEvents {
        match self {
            Self::Connection(c) => c.events(),
            Self::Session(s) => s.events(),
        }
    }
    pub(crate) fn send(&self, method: &str, params: Value) -> Async<Value> {
        match self {
            Self::Connection(c) => c.send(method, params),
            Self::Session(s) => s.send(method, params),
        }
    }
    pub(crate) fn session(&self) -> Option<&Rc<CdpCDPSession>> {
        match self {
            Self::Connection(_) => None,
            Self::Session(s) => Some(s),
        }
    }
}
