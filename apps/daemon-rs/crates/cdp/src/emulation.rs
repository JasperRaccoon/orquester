//! `cdp/EmulationManager.ts`: the viewport, and the background a screenshot leaves out.
use crate::connection::{CDPSession, CdpCDPSession};
use crate::page::Viewport;
use indexmap::IndexMap;
use rt::{Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

/// `EmulatedState`: what every session of the page is told, each once.
#[derive(Default)]
struct EmulatedState<T> {
    value: T,
    active: bool,
    told: Rc<RefCell<HashSet<String>>>,
}

pub(crate) struct EmulationManager {
    this: Weak<Self>,
    client: RefCell<Rc<CdpCDPSession>>,
    /// Sessions of pages that render ahead of being shown.
    secondary: RefCell<IndexMap<String, Rc<CdpCDPSession>>>,
    viewport: RefCell<EmulatedState<Option<Viewport>>>,
    transparent_background: RefCell<EmulatedState<bool>>,
    emulating_mobile: Cell<bool>,
    has_touch: Cell<bool>,
}
impl EmulationManager {
    pub(crate) fn new(client: &Rc<CdpCDPSession>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            client: RefCell::new(client.clone()),
            secondary: RefCell::default(),
            viewport: RefCell::default(),
            transparent_background: RefCell::default(),
            emulating_mobile: Cell::new(false),
            has_touch: Cell::new(false),
        })
    }
    pub(crate) fn update_client(&self, client: &Rc<CdpCDPSession>) {
        let _old = self.client.replace(client.clone());
        self.secondary.borrow_mut().shift_remove(&client.id());
    }
    pub(crate) fn register_speculative_session(&self, client: &Rc<CdpCDPSession>) {
        self.secondary.borrow_mut().insert(client.id(), client.clone());
        let (e, id) = (self.this.clone(), client.id());
        client.events().disconnected.once(move |_| {
            let _client = e.upgrade().and_then(|e| e.secondary.borrow_mut().shift_remove(&id));
        });
        self.sync_viewport().detach();
        self.sync_background().detach();
    }
    fn clients(&self, told: &RefCell<HashSet<String>>) -> Vec<Rc<CdpCDPSession>> {
        let primary = self.client.borrow().clone();
        let secondary = self.secondary.borrow();
        let all = std::iter::once(primary).chain(secondary.values().cloned());
        all.filter(|c| told.borrow_mut().insert(c.id())).collect()
    }
    /// True when the page has to be loaded again to notice (`isMobile` or `hasTouch` changed).
    pub(crate) async fn emulate_viewport(&self, viewport: Option<&Viewport>) -> Result<bool> {
        if viewport.is_none() && !self.viewport.borrow().active {
            return Ok(false);
        }
        *self.viewport.borrow_mut() = EmulatedState { value: viewport.cloned(), active: viewport.is_some(), told: Rc::default() };
        self.sync_viewport().await?;
        let mobile = viewport.is_some_and(|v| v.is_mobile);
        let touch = viewport.is_some_and(|v| v.has_touch);
        let changed = self.emulating_mobile.replace(mobile) != mobile;
        Ok(self.has_touch.replace(touch) != touch || changed)
    }
    fn sync_viewport(&self) -> Promise<Result<()>> {
        let (viewport, told) = {
            let state = self.viewport.borrow();
            (state.value.clone(), state.told.clone())
        };
        let applied: Vec<_> = self.clients(&told).into_iter().map(|client| {
            let touch = json!({ "enabled": viewport.as_ref().is_some_and(|v| v.has_touch) });
            let metrics = match &viewport {
                None => client.call("Emulation.clearDeviceMetricsOverride", Value::Null),
                Some(v) => client.call("Emulation.setDeviceMetricsOverride", json!({
                    "mobile": v.is_mobile, "width": v.width, "height": v.height, "deviceScaleFactor": rt::json::number(v.device_scale_factor.unwrap_or(1.0)),
                    "screenOrientation": if v.is_landscape { json!({ "angle": 90, "type": "landscapePrimary" }) } else { json!({ "angle": 0, "type": "portraitPrimary" }) },
                })),
            };
            let touch = client.call("Emulation.setTouchEmulationEnabled", touch);
            let emulates = viewport.is_some();
            let metrics = rt::spawn(async move {
                match metrics.await {
                    Err(e) if !e.message().contains("Target does not support metrics override") => Err(e),
                    _ => Ok(()),
                }
            });
            rt::spawn(async move {
                let applied = tokio::try_join!(metrics, touch).map(drop);
                if emulates { applied } else { Ok(()) }
            })
        }).collect();
        rt::spawn(async move { rt::promise::all(applied).await.map(drop) })
    }
    /// `setTransparentBackgroundColor` and `resetDefaultBackgroundColor`.
    pub(crate) fn set_transparent_background(&self, transparent: bool) -> Promise<Result<()>> {
        *self.transparent_background.borrow_mut() = EmulatedState { value: transparent, active: true, told: Rc::default() };
        self.sync_background()
    }
    fn sync_background(&self) -> Promise<Result<()>> {
        let (params, active, told) = {
            let state = self.transparent_background.borrow();
            let params = if state.value { json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } }) } else { json!({}) };
            (params, state.active, state.told.clone())
        };
        if !active {
            return Promise::resolved(Ok(()));
        }
        let sent: Vec<_> = self.clients(&told).iter().map(|c| c.call("Emulation.setDefaultBackgroundColorOverride", params.clone())).collect();
        rt::spawn(async move { rt::promise::all(sent).await.map(drop) })
    }
}
