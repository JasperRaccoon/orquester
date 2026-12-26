//! `cdp/FrameManager.ts` and `cdp/FrameTree.ts`: the frames of a page, and which session each is reached through.
use crate::connection::{CDPSession, CdpCDPSession};
use crate::errors::is_target_closed;
use crate::events::once;
use crate::frame::Frame;
use crate::isolated_world::{ExecutionContext, INTERNAL_URL};
use crate::network_manager::NetworkManager;
use crate::page::{CdpPage, Page};
use crate::target::Target;
use crate::util::{PACKAGE_VERSION, TimeoutSettings, this};
use crate::value::{text, text_or_empty};
use indexmap::{IndexMap, IndexSet};
use rt::events::Emitter;
use rt::{Deferred, Error, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

/// A page that is replaced by its prerendered one gets this long to say so.
const TIME_FOR_WAITING_FOR_SWAP: i64 = 100;

#[derive(Default)]
pub(crate) struct FrameTree {
    frames: RefCell<IndexMap<String, Rc<Frame>>>,
    parent_ids: RefCell<HashMap<String, String>>,
    child_ids: RefCell<HashMap<String, IndexSet<String>>>,
    main_frame: RefCell<Option<Rc<Frame>>>,
    is_main_frame_stale: Cell<bool>,
}
impl FrameTree {
    pub(crate) fn main_frame(&self) -> Option<Rc<Frame>> {
        self.main_frame.borrow().clone()
    }
    pub(crate) fn frame(&self, id: &str) -> Option<Rc<Frame>> {
        self.frames.borrow().get(id).cloned()
    }
    pub(crate) fn frames(&self) -> Vec<Rc<Frame>> {
        self.frames.borrow().values().cloned().collect()
    }
    fn add(&self, frame: &Rc<Frame>) {
        self.frames.borrow_mut().insert(frame.id(), frame.clone());
        if let Some(parent) = &frame.parent_id {
            self.parent_ids.borrow_mut().insert(frame.id(), parent.clone());
            self.child_ids.borrow_mut().entry(parent.clone()).or_default().insert(frame.id());
        } else if self.main_frame.borrow().is_none() || self.is_main_frame_stale.get() {
            let _old = self.main_frame.replace(Some(frame.clone()));
            self.is_main_frame_stale.set(false);
        }
    }
    fn remove(&self, frame: &Frame) {
        let id = frame.id();
        let _frame = self.frames.borrow_mut().shift_remove(&id);
        self.parent_ids.borrow_mut().remove(&id);
        match &frame.parent_id {
            Some(parent) => _ = self.child_ids.borrow_mut().get_mut(parent).map(|c| c.shift_remove(&id)),
            None => self.is_main_frame_stale.set(true),
        }
    }
    pub(crate) fn child_frames(&self, id: &str) -> Vec<Rc<Frame>> {
        let children = self.child_ids.borrow().get(id).cloned().unwrap_or_default();
        children.iter().filter_map(|id| self.frame(id)).collect()
    }
    pub(crate) fn parent_frame(&self, id: &str) -> Option<Rc<Frame>> {
        let parent = self.parent_ids.borrow().get(id).cloned()?;
        self.frame(&parent)
    }
}

/// `CdpPreloadScript`: its identifier in each frame it was added to.
struct PreloadScript {
    source: String,
    ids: RefCell<Vec<(Weak<Frame>, String)>>,
}
impl PreloadScript {
    fn id_for(&self, frame: &Rc<Frame>) -> Option<String> {
        let ids = self.ids.borrow();
        ids.iter().find(|(f, _)| std::ptr::eq(f.as_ptr(), Rc::as_ptr(frame))).map(|(_, id)| id.clone()).filter(|id| !id.is_empty())
    }
    async fn add_to(self: Rc<Self>, frame: Rc<Frame>) -> Result<()> {
        if frame.detached() {
            return Err(Error::new(format!("Attempted to use detached Frame '{}'.", frame.id())));
        }
        let Some(client) = frame.cdp_client() else { return Ok(()) };
        let shares_parent_session = frame.parent_frame().and_then(|p| p.cdp_client()).is_some_and(|c| Rc::ptr_eq(&c, &client));
        if shares_parent_session || self.id_for(&frame).is_some() {
            return Ok(());
        }
        let answer = client.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": self.source })).await?;
        self.ids.borrow_mut().push((Rc::downgrade(&frame), text_or_empty(&answer, "identifier").to_owned()));
        Ok(())
    }
}

type Pending = Box<dyn FnOnce(&FrameManager)>;

pub(crate) struct FrameManager {
    this: Weak<Self>,
    page: Weak<CdpPage>,
    pub(crate) network: Rc<NetworkManager>,
    pub(crate) timeout_settings: Rc<TimeoutSettings>,
    isolated_worlds: RefCell<HashSet<String>>,
    client: RefCell<Rc<CdpCDPSession>>,
    scripts: RefCell<IndexMap<String, Rc<PreloadScript>>>,
    pub(crate) tree: FrameTree,
    navigated_early: RefCell<HashSet<String>>,
    /// `Some` while a frame tree is asked for: frame events wait for it.
    pending: RefCell<Option<Vec<Pending>>>,
    pub(crate) lifecycle_event: Emitter<()>,
}
impl FrameManager {
    pub(crate) fn new(client: &Rc<CdpCDPSession>, page: Weak<CdpPage>, timeout_settings: Rc<TimeoutSettings>, network_enabled: bool) -> Rc<Self> {
        let manager = Rc::new_cyclic(|this: &Weak<Self>| Self {
            this: this.clone(),
            page,
            network: NetworkManager::new(this.clone(), network_enabled),
            timeout_settings,
            isolated_worlds: RefCell::default(),
            client: RefCell::new(client.clone()),
            scripts: RefCell::default(),
            tree: FrameTree::default(),
            navigated_early: RefCell::default(),
            pending: RefCell::default(),
            lifecycle_event: Emitter::new(),
        });
        manager.listen(client);
        manager.watch_primary(client);
        manager
    }
    pub(crate) fn page(&self) -> Option<Rc<CdpPage>> {
        self.page.upgrade()
    }
    fn watch_primary(&self, client: &Rc<CdpCDPSession>) {
        let m = self.this.clone();
        once(&client.events().disconnected, move |_| {
            if let Some(m) = m.upgrade() {
                rt::spawn(async move { m.on_client_disconnect().await }).detach();
            }
        });
    }
    async fn on_client_disconnect(&self) {
        let Some(main) = self.tree.main_frame() else { return };
        // Without a browser no other page takes its place.
        if self.page().is_none_or(|p| !p.cdp_browser().connection().closed()) {
            for child in main.child_frames() {
                self.remove_frames_recursively(&child);
            }
            let swapped = Deferred::new();
            let s = swapped.clone();
            let subscription = main.events.swapped_by_activation.once(move |_| _ = s.resolve(()));
            let in_time = rt::time::timeout(TIME_FOR_WAITING_FOR_SWAP, swapped.promise()).await.is_some();
            subscription.off();
            if in_time {
                return;
            }
        }
        self.remove_frames_recursively(&main);
    }
    pub(crate) async fn swap_frame_tree(&self, client: &Rc<CdpCDPSession>) -> Result<()> {
        let _old = self.client.replace(client.clone());
        let frame = self.tree.main_frame();
        if let (Some(frame), Some(target)) = (&frame, client.target()) {
            self.navigated_early.borrow_mut().insert(target.id());
            self.tree.remove(frame);
            frame.update_id(&target.id());
            self.tree.add(frame);
            frame.update_client(client);
        }
        self.listen(client);
        self.watch_primary(client);
        self.initialize(client, frame.as_ref()).await?;
        self.network.add_client(client).await?;
        if let Some(frame) = frame {
            // The loading of a page shown at once.
            frame.has_started_loading.set(true);
            frame.on_loading_stopped();
            frame.events.swapped_by_activation.emit(&());
        }
        Ok(())
    }
    fn listen(&self, session: &Rc<CdpCDPSession>) {
        type Handler = fn(&FrameManager, &Rc<CdpCDPSession>, &Value);
        let handlers: [(&str, Handler); 8] = [
            ("Page.frameAttached", |m, s, e| m.on_frame_attached(s, text_or_empty(e, "frameId"), text_or_empty(e, "parentFrameId"))),
            ("Page.frameNavigated", |m, _, e| {
                if let Some(committed) = m.commit_navigation(e.get("frame").unwrap_or(&Value::Null)) {
                    committed(m, text_or_empty(e, "type"));
                }
            }),
            ("Page.navigatedWithinDocument", |m, _, e| m.on_navigated_within_document(text_or_empty(e, "frameId"), text_or_empty(e, "url"))),
            ("Page.frameDetached", |m, _, e| m.on_frame_detached(text_or_empty(e, "frameId"), text_or_empty(e, "reason"))),
            ("Page.frameStartedLoading", |m, _, e| {
                if let Some(f) = m.tree.frame(text_or_empty(e, "frameId")) {
                    f.has_started_loading.set(true);
                }
            }),
            ("Page.frameStoppedLoading", |m, _, e| {
                if let Some(f) = m.tree.frame(text_or_empty(e, "frameId")) {
                    f.on_loading_stopped();
                    m.lifecycle_event.emit(&());
                }
            }),
            ("Runtime.executionContextCreated", |m, s, e| m.on_context_created(e.get("context").unwrap_or(&Value::Null), s)),
            ("Page.lifecycleEvent", |m, _, e| {
                if let Some(f) = m.tree.frame(text_or_empty(e, "frameId")) {
                    f.on_lifecycle_event(text_or_empty(e, "loaderId"), text_or_empty(e, "name"));
                    m.lifecycle_event.emit(&());
                }
            }),
        ];
        for (event, handler) in handlers {
            let (m, s) = (self.this.clone(), Rc::downgrade(session));
            session.events().on(event, move |params| {
                let (Some(m), Some(s)) = (m.upgrade(), s.upgrade()) else { return };
                if event == "Page.frameNavigated" {
                    let id = params.pointer("/frame/id").and_then(Value::as_str).unwrap_or_default();
                    m.navigated_early.borrow_mut().insert(id.to_owned());
                }
                if let Some(pending) = &mut *m.pending.borrow_mut() {
                    let params = params.clone();
                    return pending.push(Box::new(move |m| handler(m, &s, &params)));
                }
                handler(&m, &s, params);
            });
        }
    }
    /// The frame tree is known: what waited for it goes on, in order.
    fn frame_tree_handled(&self) {
        let pending = self.pending.take();
        pending.into_iter().flatten().for_each(|f| f(self));
    }
    pub(crate) async fn initialize(&self, client: &Rc<CdpCDPSession>, frame: Option<&Rc<Frame>>) -> Result<()> {
        self.frame_tree_handled();
        *self.pending.borrow_mut() = Some(Vec::new());
        // All of it is sent now, while the target is paused; events of frames and contexts wait until the frame tree is there.
        let mut steps: Vec<rt::Promise<Result<()>>> = Vec::new();
        let done = |answer: crate::Async<Value>| rt::spawn(async move { answer.await.map(drop) });
        let (network, c) = (self.network.clone(), client.clone());
        steps.push(rt::spawn(async move { network.add_client(&c).await }));
        steps.push(done(client.call("Page.enable", Value::Null)));
        let (m, c, tree) = (this(&self.this), client.clone(), client.call("Page.getFrameTree", Value::Null));
        steps.push(rt::spawn(async move {
            let answer = tree.await?;
            let mut navigated = Vec::new();
            m.handle_frame_tree(&c, answer.get("frameTree").unwrap_or(&Value::Null), &mut navigated);
            for committed in navigated {
                committed(&m, "Navigation");
            }
            m.frame_tree_handled();
            Ok(())
        }));
        steps.push(done(client.call("Page.setLifecycleEventsEnabled", json!({ "enabled": true }))));
        let (m, c, enabled) = (this(&self.this), client.clone(), client.call("Runtime.enable", Value::Null));
        steps.push(rt::spawn(async move {
            enabled.await?;
            m.create_isolated_world(&c).await
        }));
        if let Some(frame) = frame {
            let scripts: Vec<_> = self.scripts.borrow().values().cloned().collect();
            steps.extend(scripts.into_iter().map(|s| rt::spawn(s.add_to(frame.clone()))));
        }
        if self.page().is_some_and(|p| p.cdp_browser().issues_enabled()) {
            steps.push(done(client.call("Audits.enable", Value::Null)));
        }
        match rt::promise::all(steps).await {
            Ok(_) => Ok(()),
            Err(e) => {
                self.frame_tree_handled();
                // The target may close before it is set up.
                if is_target_closed(&e) { Ok(()) } else { Err(e) }
            }
        }
    }
    pub(crate) fn main_frame(&self) -> Result<Rc<Frame>> {
        self.tree.main_frame().ok_or_else(|| Error::new("Requesting main frame too early!"))
    }
    pub(crate) async fn evaluate_on_new_document(&self, source: String) -> Result<String> {
        let main = self.main_frame()?;
        let client = main.cdp_client().ok_or_else(|| Error::new("Requesting main frame too early!"))?;
        let answer = client.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": source })).await?;
        let identifier = text_or_empty(&answer, "identifier").to_owned();
        let script = Rc::new(PreloadScript { source, ids: RefCell::new(vec![(Rc::downgrade(&main), identifier.clone())]) });
        self.scripts.borrow_mut().insert(identifier.clone(), script.clone());
        rt::promise::all(self.tree.frames().into_iter().map(|f| script.clone().add_to(f))).await?;
        Ok(identifier)
    }
    pub(crate) async fn remove_script_to_evaluate_on_new_document(&self, identifier: &str) -> Result<()> {
        let script = self.scripts.borrow_mut().shift_remove(identifier);
        let script = script.ok_or_else(|| Error::new(format!("Script to evaluate on new document with id {identifier} not found")))?;
        let removals: Vec<_> = self.tree.frames().iter().filter_map(|frame| {
            let id = script.id_for(frame)?;
            Some(frame.cdp_client()?.call("Page.removeScriptToEvaluateOnNewDocument", json!({ "identifier": id })))
        }).collect();
        rt::promise::all_settled(removals).await;
        Ok(())
    }
    pub(crate) fn on_attached_to_target(&self, target: &Rc<Target>) {
        let info = target.info();
        let Some(session) = target.session().filter(|_| info.kind == "iframe") else { return };
        let frame = self.tree.frame(&info.target_id);
        if let Some(f) = &frame {
            f.update_client(&session);
        }
        self.listen(&session);
        let m = this(&self.this);
        rt::spawn(async move { m.initialize(&session, frame.as_ref()).await }).detach();
    }

    fn handle_frame_tree(&self, session: &Rc<CdpCDPSession>, tree: &Value, navigated: &mut Vec<Committed>) {
        let frame = tree.get("frame").unwrap_or(&Value::Null);
        let id = text_or_empty(frame, "id");
        if let Some(parent) = text(frame, "parentId") {
            self.on_frame_attached(session, id, parent);
        }
        let told = self.navigated_early.borrow_mut().remove(id);
        if !told {
            navigated.extend(self.commit_navigation(frame));
        }
        for child in tree.get("childFrames").and_then(Value::as_array).into_iter().flatten() {
            self.handle_frame_tree(session, child, navigated);
        }
    }
    fn on_frame_attached(&self, session: &Rc<CdpCDPSession>, id: &str, parent_id: &str) {
        if let Some(frame) = self.tree.frame(id) {
            // A frame of another process that comes back is attached to its parent before its own target goes.
            let parent = self.tree.frame(parent_id).and_then(|p| p.cdp_client());
            let moved = parent.is_some_and(|p| frame.cdp_client().is_none_or(|c| !Rc::ptr_eq(&c, &p)));
            if moved {
                frame.update_client(session);
            }
            return;
        }
        let frame = Frame::new(self.this.clone(), &self.timeout_settings, id, Some(parent_id), Some(session.clone()));
        self.tree.add(&frame);
        if let Some(p) = self.page() {
            p.events().frameattached.emit(&frame);
        }
    }
    /// `#onFrameNavigated` up to its await; what it gives is the rest. A frame nobody attached is never heard of again.
    fn commit_navigation(&self, payload: &Value) -> Option<Committed> {
        let id = text_or_empty(payload, "id");
        let known = self.tree.frame(id);
        for child in known.iter().flat_map(|f| f.child_frames()) {
            self.remove_frames_recursively(&child);
        }
        let frame = match known {
            Some(f) if text(payload, "parentId").is_none() => {
                self.tree.remove(&f);
                self.tree.add(&f);
                f
            }
            Some(f) => f,
            None if text(payload, "parentId").is_none() => {
                let client = self.client.borrow().clone();
                let f = Frame::new(self.this.clone(), &self.timeout_settings, id, None, Some(client));
                self.tree.add(&f);
                f
            }
            None => return None,
        };
        let payload = payload.clone();
        Some(Box::new(move |m, navigation| {
            frame.navigated(&payload);
            m.tell_navigated(&frame, navigation);
        }))
    }
    fn tell_navigated(&self, frame: &Rc<Frame>, navigation: &str) {
        if let Some(p) = self.page() {
            p.events().framenavigated.emit(frame);
        }
        frame.events.navigated.emit(&navigation.to_owned());
    }
    async fn create_isolated_world(&self, session: &Rc<CdpCDPSession>) -> Result<()> {
        let name = utility_world_name();
        let key = format!("{}:{name}", session.id());
        if self.isolated_worlds.borrow().contains(&key) {
            return Ok(());
        }
        let source = format!("//# sourceURL={INTERNAL_URL}");
        session.call("Page.addScriptToEvaluateOnNewDocument", json!({ "source": source, "worldName": name })).await?;
        let frames = self.tree.frames().into_iter().filter(|f| f.cdp_client().is_some_and(|c| Rc::ptr_eq(&c, session)));
        // A frame may be gone before it hears of this.
        let created: Vec<_> = frames.map(|f| session.call("Page.createIsolatedWorld", json!({ "frameId": f.id(), "worldName": name, "grantUniveralAccess": true }))).collect();
        rt::promise::all_settled(created).await;
        self.isolated_worlds.borrow_mut().insert(key);
        Ok(())
    }
    fn on_navigated_within_document(&self, id: &str, url: &str) {
        let Some(frame) = self.tree.frame(id) else { return };
        frame.set_url(url);
        frame.events.navigated_within_document.emit(&());
        self.tell_navigated(&frame, "Navigation");
    }
    fn on_frame_detached(&self, id: &str, reason: &str) {
        let Some(frame) = self.tree.frame(id) else { return };
        match reason {
            "remove" => self.remove_frames_recursively(&frame),
            // It goes on in another process.
            "swap" => _ = frame.events.swapped.emit(&()),
            _ => {}
        }
    }
    fn on_context_created(&self, payload: &Value, session: &Rc<CdpCDPSession>) {
        let frame = payload.pointer("/auxData/frameId").and_then(Value::as_str).and_then(|id| self.tree.frame(id));
        let Some(frame) = frame else { return };
        // Another session of the same page tells of it too.
        let Some(client) = frame.cdp_client().filter(|c| Rc::ptr_eq(c, session)) else { return };
        let world = if rt::json::truthy_opt(payload.pointer("/auxData/isDefault")) {
            &frame.main_world
        } else if text(payload, "name") == Some(&utility_world_name()) {
            &frame.utility_world
        } else {
            return;
        };
        world.set_context(ExecutionContext::new(&client, payload, world));
    }
    fn remove_frames_recursively(&self, frame: &Rc<Frame>) {
        for child in frame.child_frames() {
            self.remove_frames_recursively(&child);
        }
        self.tree.remove(frame);
        if let Some(p) = self.page() {
            p.on_frame_detached(frame);
        }
        frame.events.detached.emit(&());
        // Last: it lets go of its listeners.
        frame.dispose();
    }
}
/// The half of a navigation after its frame is known, with the kind of navigation.
type Committed = Box<dyn FnOnce(&FrameManager, &str)>;

fn utility_world_name() -> String {
    format!("__puppeteer_utility_world__{PACKAGE_VERSION}")
}
