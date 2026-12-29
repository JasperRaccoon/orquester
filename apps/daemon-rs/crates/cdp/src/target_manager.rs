//! `cdp/TargetManager.ts`: attaches to every target as it appears, before it runs.
use crate::connection::{CDPSession, CdpCDPSession, Connection};
use crate::events::{Channel, Subscriptions};
use crate::target::{Target, TargetInfo};
use crate::value::text_or_empty;
use indexmap::IndexMap;
use rt::events::Emitter;
use rt::{Deferred, Error, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

/// Makes the target of a `targetInfo`.
type TargetFactory = Box<dyn Fn(TargetInfo, Option<Rc<CdpCDPSession>>) -> Option<Rc<Target>>>;
/// `targetFilter`: false leaves a target alone.
pub type TargetFilterCallback = Rc<dyn Fn(&Target) -> bool>;

pub(crate) struct TargetManager {
    this: Weak<Self>,
    connection: Rc<Connection>,
    /// The type of every target there is, by its id.
    discovered: RefCell<HashMap<String, String>>,
    by_target_id: RefCell<IndexMap<String, Rc<Target>>>,
    by_session_id: RefCell<HashMap<String, Rc<Target>>>,
    ignored: RefCell<HashSet<String>>,
    filter: Option<TargetFilterCallback>,
    factory: TargetFactory,
    /// The listeners on each session (`""`: the connection).
    attachments: RefCell<HashMap<String, Subscriptions>>,
    own: Subscriptions,
    ready: Deferred<()>,
    /// Tabs seen while attaching for the first time, whose page is still to come.
    awaited_tabs: RefCell<HashSet<String>>,
    initial_attach_done: Cell<bool>,
    pub(crate) available: Emitter<Rc<Target>>,
    pub(crate) gone: Emitter<Rc<Target>>,
    pub(crate) changed: Emitter<Rc<Target>>,
}
impl TargetManager {
    pub(crate) fn new(connection: &Rc<Connection>, filter: Option<TargetFilterCallback>, factory: TargetFactory) -> Rc<Self> {
        let manager = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            connection: connection.clone(),
            discovered: RefCell::default(),
            by_target_id: RefCell::default(),
            by_session_id: RefCell::default(),
            ignored: RefCell::default(),
            filter,
            factory,
            attachments: RefCell::default(),
            own: Subscriptions::default(),
            ready: Deferred::new(),
            awaited_tabs: RefCell::default(),
            initial_attach_done: Cell::new(false),
            available: Emitter::new(),
            gone: Emitter::new(),
            changed: Emitter::new(),
        });
        let listen = |event: &str, f: fn(&Self, &Value)| {
            let m = manager.this.clone();
            manager.own.add(connection.events().on(event, move |params| {
                if let Some(m) = m.upgrade() {
                    f(&m, params);
                }
            }));
        };
        listen("Target.targetCreated", Self::on_target_created);
        listen("Target.targetDestroyed", Self::on_target_destroyed);
        listen("Target.targetInfoChanged", Self::on_target_info_changed);
        let m = manager.this.clone();
        manager.own.add(connection.events().sessiondetached.on(move |session| {
            if let Some(m) = m.upgrade() {
                m.attachments.borrow_mut().remove(&session.id());
            }
        }));
        manager.listen_for_attachments(Channel::Connection(connection.clone()));
        manager
    }
    fn listen_for_attachments(&self, to: Channel) {
        let subscriptions = Subscriptions::default();
        // The session of a target that is gone is not kept by its own listeners.
        let session = to.session().map(Rc::downgrade);
        let (m, connection) = (self.this.clone(), Rc::downgrade(&self.connection));
        let channel = move || match &session {
            Some(s) => s.upgrade().map(Channel::Session),
            None => connection.upgrade().map(Channel::Connection),
        };
        let channel = Rc::new(channel);
        let (manager, of) = (m.clone(), channel.clone());
        subscriptions.add(to.events().on("Target.attachedToTarget", move |event| {
            if let (Some(m), Some(parent)) = (manager.upgrade(), of()) {
                let event = event.clone();
                rt::spawn(async move {
                    // The target may be gone, or the browser closing.
                    _ = m.on_attached(parent, &event).await;
                })
                .detach();
            }
        }));
        subscriptions.add(to.events().on("Target.detachedFromTarget", move |event| {
            if let (Some(m), Some(parent)) = (m.upgrade(), channel()) {
                m.on_detached(&parent, event);
            }
        }));
        let id = to.session().map(|s| s.id()).unwrap_or_default();
        self.attachments.borrow_mut().insert(id, subscriptions);
    }
    pub(crate) async fn initialize(&self) -> Result<()> {
        self.connection.send("Target.setDiscoverTargets", json!({ "discover": true, "filter": [{}] })).await?;
        let auto_attach = json!({ "waitForDebuggerOnStart": true, "flatten": true, "autoAttach": true, "filter": [{ "type": "page", "exclude": true }, {}] });
        self.connection.send("Target.setAutoAttach", auto_attach).await?;
        self.initial_attach_done.set(true);
        self.finish_if_ready(None);
        self.ready.promise().await;
        Ok(())
    }
    pub(crate) fn targets(&self) -> Vec<Rc<Target>> {
        self.by_target_id.borrow().values().cloned().collect()
    }
    pub(crate) fn dispose(&self) {
        self.own.dispose();
        self.attachments.borrow_mut().remove("");
    }
    /// The browser is gone: lets go of everything.
    pub(crate) fn release(&self) {
        let targets = self.by_target_id.take();
        targets.values().for_each(|t| t.release());
        self.by_session_id.borrow_mut().clear();
        self.attachments.borrow_mut().clear();
        self.available.remove_all();
        self.gone.remove_all();
        self.changed.remove_all();
    }

    fn target(&self, id: &str) -> Option<Rc<Target>> {
        self.by_target_id.borrow().get(id).cloned()
    }
    fn on_target_created(&self, event: &Value) {
        let info = TargetInfo::of(event);
        self.discovered.borrow_mut().insert(info.target_id.clone(), info.kind.clone());
        // The connection is attached to the browser already: that target has no session of its own.
        if info.kind == "browser" && info.attached && self.target(&info.target_id).is_none() {
            let id = info.target_id.clone();
            if let Some(target) = (self.factory)(info, None) {
                target.check_if_initialized();
                self.by_target_id.borrow_mut().insert(id, target);
            }
        }
    }
    fn on_target_destroyed(&self, event: &Value) {
        let id = text_or_empty(event, "targetId");
        let kind = self.discovered.borrow_mut().remove(id);
        self.finish_if_ready(Some(id));
        // Nothing is attached to a service worker: this is how it ends.
        if kind.as_deref() == Some("service_worker")
            && let Some(target) = self.target(id) {
                self.gone.emit(&target);
                self.by_target_id.borrow_mut().shift_remove(id);
            }
    }
    fn on_target_info_changed(&self, event: &Value) {
        let info = TargetInfo::of(event);
        self.discovered.borrow_mut().insert(info.target_id.clone(), info.kind.clone());
        if self.ignored.borrow().contains(&info.target_id) || !info.attached {
            return;
        }
        let Some(target) = self.target(&info.target_id) else { return };
        let previous_url = target.url();
        let was_initialized = target.is_initialized();
        // A prerendered page takes the place of the one shown.
        if target.subtype().is_some() && info.subtype.is_none()
            && let Some(session) = target.session()
                && let Some(parent) = session.parent_session() {
                    parent.events().swapped.emit(&session);
                }
        target.info_changed(info);
        if was_initialized && previous_url != target.url() {
            self.changed.emit(&target);
        }
    }
    async fn silent_detach(session: &Rc<CdpCDPSession>, parent: &Channel) {
        _ = session.call("Runtime.runIfWaitingForDebugger", Value::Null).await;
        // Not `session.detach()`, which asks the connection instead of the parent.
        _ = parent.send("Target.detachFromTarget", json!({ "sessionId": session.id() })).await;
    }
    async fn on_attached(self: Rc<Self>, parent: Channel, event: &Value) -> Result<()> {
        let info = TargetInfo::of(event);
        let id = info.target_id.clone();
        let session_id = text_or_empty(event, "sessionId");
        let session = self.connection.session(session_id).ok_or_else(|| Error::new(format!("Session {session_id} was not created.")))?;
        if !self.connection.is_auto_attached(&id) {
            return Ok(());
        }
        // A service worker with a session attached is never destroyed.
        if info.kind == "service_worker" {
            Self::silent_detach(&session, &parent).await;
            let unknown = !self.discovered.borrow().contains_key(&id);
            if self.target(&id).is_some() || self.ignored.borrow().contains(&id) || unknown {
                return Ok(());
            }
            let Some(target) = (self.factory)(info, None) else { return Ok(()) };
            target.check_if_initialized();
            self.by_target_id.borrow_mut().insert(id, target.clone());
            self.available.emit(&target);
            return Ok(());
        }
        let kind = info.kind.clone();
        let known = self.target(&id);
        let is_known = known.is_some();
        let Some(target) = known.or_else(|| (self.factory)(info, Some(session.clone()))) else { return Ok(()) };
        let parent_target = parent.session().and_then(|s| s.target());
        let tab_id = parent_target.as_ref().map(|t| t.info()).filter(|t| t.kind == "tab").map(|t| t.target_id);
        if self.filter.as_ref().is_some_and(|f| !f(&target)) {
            self.ignored.borrow_mut().insert(id);
            if let Some(tab) = &tab_id {
                self.finish_if_ready(Some(tab));
            }
            Self::silent_detach(&session, &parent).await;
            return Ok(());
        }
        if kind == "tab" && !self.initial_attach_done.get() {
            self.awaited_tabs.borrow_mut().insert(id.clone());
        }
        self.listen_for_attachments(Channel::Session(session.clone()));
        if is_known {
            session.set_target(&target);
        } else {
            target.check_if_initialized();
            self.by_target_id.borrow_mut().insert(id, target.clone());
        }
        self.by_session_id.borrow_mut().insert(session.id(), target.clone());
        if let Some(p) = &parent_target {
            p.add_child(&target);
        }
        parent.events().ready.emit(&session);
        if !is_known {
            self.available.emit(&target);
        }
        if let Some(tab) = &tab_id {
            self.finish_if_ready(Some(tab));
        }
        let auto_attach = json!({ "waitForDebuggerOnStart": true, "flatten": true, "autoAttach": true, "filter": [{}] });
        session.call("Target.setAutoAttach", auto_attach).detach();
        session.call("Runtime.runIfWaitingForDebugger", Value::Null).detach();
        Ok(())
    }
    fn finish_if_ready(&self, target_id: Option<&str>) {
        if let Some(id) = target_id {
            self.awaited_tabs.borrow_mut().remove(id);
        }
        if self.initial_attach_done.get() && self.awaited_tabs.borrow().is_empty() {
            self.ready.resolve(());
        }
    }
    fn on_detached(&self, parent: &Channel, event: &Value) {
        let target = self.by_session_id.borrow_mut().remove(text_or_empty(event, "sessionId"));
        let Some(target) = target else { return };
        if let Some(p) = parent.session().and_then(|s| s.target()) {
            p.remove_child(&target);
        }
        let _old = self.by_target_id.borrow_mut().shift_remove(&target.id());
        self.gone.emit(&target);
        // After its page told that it closed.
        let target = target.clone();
        rt::spawn(async move {
            rt::promise::after_microtasks(24).await;
            target.release();
        })
        .detach();
    }
}
