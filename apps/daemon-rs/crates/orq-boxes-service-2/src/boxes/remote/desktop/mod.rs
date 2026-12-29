//! Port of apps/daemon/src/boxes/remote/desktop/index.ts
//!
//! Linux VM desktops (Ephemeral AI VMs): what the desktop manager needs from the boxes ([`DesktopBoxes`]): a [`BoxDesktopHost`] per Linux box, the box's
//! desktop stack status and its install (through the daemon's one [`BoxGuiInstaller`], `remote::gui`, whose memo the box wiring forgets with the box), and
//! the box changes it follows (link up/down, destroyed).
//!
//! A box whose record is gone or on its way out (destroying, destroy-failed, destroyed) has no host: its desktops end stopped. So does a macOS or Windows
//! box (desktops need Linux; the routes refuse them before that).
use super::gui::{BoxGuiInstallOptions, BoxGuiInstaller, BoxGuiStatusOptions, BoxGuiUnavailableError};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DESKTOP_UNAVAILABLE_CODE, DesktopHostStatus, DesktopVoxlStatus};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxHub, BoxRegistry, BoxToolingProvisioner};
use orq_boxes_remote_1::boxes::remote::desktop::suggestions::box_desktop_refusal;
use orq_desktops_1::desktops::desktop_host::{DesktopBoxes, DesktopHost, DesktopVoxlOptions};
use orq_desktops_1::desktops::manager::DesktopError;
use orq_desktops_1::desktops::voxl::ReadVoxlStatus;
use rt::abort::AbortSignal;
use rt::{Error, Result};
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::Rc;

pub mod host;
pub mod tmux;

pub use host::BoxDesktopHost;
use host::BoxDesktopHostOptions;

/// What [`BoxDesktops`] uses: [`Self::new`], then the optional fields.
#[derive(Clone)]
pub struct BoxDesktopsDeps {
    /// Only `get` and `on_change` are used.
    pub registry: Rc<dyn BoxRegistry>,
    /// Only `get` and `on_connection_change` are used.
    pub hub: Rc<dyn BoxHub>,
    /// Only `desktop_status` and `ensure_desktop` are used.
    pub installer: Rc<dyn BoxGuiInstaller>,
    /// Only `contribution` is used.
    pub tooling: Option<Rc<dyn BoxToolingProvisioner>>,
    /// The private tmux server desktops use in each box (tests use their own).
    pub tmux_server: Option<String>,
    /// The host's voxl, copied into each VM for its desktops (`None`: none).
    pub voxl: Option<ReadVoxlStatus>,
}
impl BoxDesktopsDeps {
    /// Every optional one left out.
    pub fn new(registry: Rc<dyn BoxRegistry>, hub: Rc<dyn BoxHub>, installer: Rc<dyn BoxGuiInstaller>) -> Self {
        Self { registry, hub, installer, tooling: None, tmux_server: None, voxl: None }
    }
}

/// A box record that no longer runs anything a desktop could use.
fn gone_state(state: &str) -> bool {
    matches!(state, "destroying" | "destroy-failed" | "destroyed")
}
const NOT_CONNECTED: &str = "The VM is not connected right now; try again once it is back.";

/// The refusal of a box without a desktop host.
fn no_desktops() -> DesktopError {
    DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, "This project's VM cannot run desktops.")
}

/// A box whose `orq-agent` predates `unix` channels. The hub asks an outdated agent to update on every connect; one keeping processes alive for the
/// daemon (terminals, agent chats) defers the update until they have ended.
const AGENT_TOO_OLD: &str =
    "The VM's orq-agent is too old for desktops. It updates itself once the terminals and agent chats it keeps running in the VM have ended.";
const AGENT_TOO_OLD_HINT: &str = "Close (or let finish) this VM's terminals and agent chats, then open the desktop again; or recreate the VM.";

fn agent_too_old_status() -> DesktopHostStatus {
    DesktopHostStatus { warnings: vec![AGENT_TOO_OLD.into()], install_hint: Some(AGENT_TOO_OLD_HINT.into()), ..Default::default() }
}

/// The installer's refusal ([`BoxGuiUnavailableError`], or its code on any error) as a message and a hint, else `None`.
fn gui_refusal(error: &Error) -> Option<(String, Option<String>)> {
    if let Some(error) = error.downcast_ref::<BoxGuiUnavailableError>() {
        return Some((error.message.clone(), error.hint.clone()));
    }
    if error.code() != Some(BoxGuiUnavailableError::CODE) {
        return None;
    }
    let message = error.message();
    let message = if message.is_empty() { "The VM cannot run desktops.".to_owned() } else { message.to_string() };
    Some((message, error.prop("hint").and_then(|hint| hint.as_str().map(str::to_owned))))
}
/// The boxes' desktops.
pub struct BoxDesktops {
    deps: BoxDesktopsDeps,
    hosts: Rc<RefCell<IndexMap<String, Rc<BoxDesktopHost>>>>,
}
impl BoxDesktops {
    pub fn new(deps: BoxDesktopsDeps) -> Rc<Self> {
        Rc::new(Self { deps, hosts: Rc::default() })
    }
    /// [`DesktopBoxes::host`] as the box's own type: the same object while the box can run desktops.
    pub fn box_host(&self, box_id: &str) -> Option<Rc<BoxDesktopHost>> {
        let record = self.deps.registry.get(box_id);
        let linux = match self.deps.hub.get(box_id) {
            Some(connection) => box_desktop_refusal(connection.sys().os).is_none(),
            None => record.as_ref().is_some_and(|record| matches!(record.kind.as_str(), "linux" | "linux-gpu")),
        };
        if !linux || record.is_none_or(|record| gone_state(&record.state)) {
            self.forget(box_id);
            return None;
        }
        if let Some(host) = self.hosts.borrow().get(box_id) {
            return Some(host.clone());
        }
        let (hub, id) = (self.deps.hub.clone(), box_id.to_owned());
        let host = BoxDesktopHost::new(BoxDesktopHostOptions {
            tooling: self.deps.tooling.clone(),
            tmux_server: self.deps.tmux_server.clone().filter(|server| !server.is_empty()),
            host_voxl: self.deps.voxl.clone(),
            ..BoxDesktopHostOptions::new(box_id, Rc::new(move || hub.get(&id)))
        });
        self.hosts.borrow_mut().insert(box_id.to_owned(), host.clone());
        Some(host)
    }
    /// Drop a gone box's host (the installer's own memo is the box wiring's to forget).
    fn forget(&self, box_id: &str) {
        let gone = self.hosts.borrow_mut().shift_remove(box_id);
        drop(gone);
    }
    /// Whether the box's `orq-agent` carries `unix` channels (a link that drops while asking: 409).
    async fn unix_channels(&self, box_id: &str) -> Result<bool> {
        let asked = match self.box_host(box_id) {
            Some(host) => host.unix_channels().await.ok(),
            None => None,
        };
        asked.ok_or_else(|| DesktopError::new(409, "DESKTOP_BOX_UNREACHABLE", NOT_CONNECTED).into())
    }
    fn connection(&self, box_id: &str) -> Result<Rc<dyn BoxConnection>> {
        if self.box_host(box_id).is_none() {
            return Err(no_desktops().into());
        }
        let connection = self.deps.hub.get(box_id).filter(|connection| connection.connected());
        connection.ok_or_else(|| DesktopError::new(409, "DESKTOP_BOX_UNREACHABLE", NOT_CONNECTED).into())
    }
}
#[async_trait(?Send)]
impl DesktopBoxes for BoxDesktops {
    fn host(&self, box_id: &str) -> Option<Rc<dyn DesktopHost>> {
        self.box_host(box_id).map(|host| host as Rc<dyn DesktopHost>)
    }
    async fn status(&self, box_id: &str) -> Result<DesktopHostStatus> {
        let connection = self.connection(box_id)?;
        if !self.unix_channels(box_id).await? {
            return Ok(agent_too_old_status());
        }
        let status = self.deps.installer.desktop_status(connection, BoxGuiStatusOptions::default()).await?;
        // The box may have started going away while its status was read.
        let host = self.box_host(box_id).ok_or_else(no_desktops)?;
        // voxl is optional: a status read only checks a copy already there.
        let voxl = host.voxl(DesktopVoxlOptions { probe_only: true }).await.unwrap_or_else(|error| DesktopVoxlStatus {
            available: false,
            version: None,
            path: None,
            reason: Some(format!("voxl could not be checked in the VM: {}", error.message())),
        });
        Ok(DesktopHostStatus { voxl: Some(voxl), ..status })
    }
    async fn ensure(&self, box_id: &str, on_progress: Rc<dyn for<'l> Fn(&'l str)>, signal: Option<AbortSignal>) -> Result<DesktopHostStatus> {
        let connection = self.connection(box_id)?;
        if !self.unix_channels(box_id).await? {
            return Err(DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, AGENT_TOO_OLD).with_hint(Some(AGENT_TOO_OLD_HINT.into())).into());
        }
        let options = BoxGuiInstallOptions { signal, on_progress: Some(on_progress) };
        let error = match self.deps.installer.ensure_desktop(connection.clone(), options).await {
            Ok(status) => return Ok(status),
            Err(error) => error,
        };
        if let Some((message, hint)) = gui_refusal(&error) {
            return Err(DesktopError::new(409, DESKTOP_UNAVAILABLE_CODE, message).with_hint(hint).into());
        }
        if !connection.connected() {
            return Err(DesktopError::new(409, "DESKTOP_BOX_UNREACHABLE", NOT_CONNECTED).into());
        }
        let message = format!("Installing the desktop packages in the VM failed: {}", error.message());
        Err(DesktopError::new(500, "DESKTOP_INSTALL_FAILED", message).into())
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        let (registry, hosts, changed) = (self.deps.registry.clone(), self.hosts.clone(), listener.clone());
        let off_registry = self.deps.registry.on_change(Rc::new(move |box_id| {
            if registry.get(box_id).is_none_or(|record| gone_state(&record.state)) {
                let gone = hosts.borrow_mut().shift_remove(box_id);
                drop(gone);
            }
            changed(box_id);
        }));
        let off_hub = self.deps.hub.on_connection_change(Rc::new(move |box_id, _| listener(box_id)));
        Subscription::new(move || {
            off_registry.off();
            off_hub.off();
        })
    }
}

#[cfg(test)]
#[path = "desktops_test.rs"]
mod desktops_test;
#[cfg(test)]
#[path = "vm_desktop_integration_test.rs"]
mod vm_desktop_integration_test;
