//! Port of apps/daemon/src/boxes/remote/desktop/index.ts
//!
//! Linux VM desktops (Ephemeral AI VMs): what the desktop manager needs from the boxes ([`DesktopBoxes`]): a [`BoxDesktopHost`] per Linux box, the box's
//! desktop stack status and its install (through the daemon's one [`BoxGuiInstaller`], `remote::gui`, whose memo the box wiring forgets with the box), and
//! the box changes it follows (link up/down, destroyed).
//!
//! A box whose record is gone or on its way out (destroying, destroy-failed, destroyed) has no host: its desktops end stopped. So does a macOS or Windows
//! box (desktops need Linux; the routes refuse them before that).
use super::gui::BoxGuiInstaller;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DesktopHostStatus;
use orq_boxes_1::boxes::contracts::{BoxHub, BoxRegistry, BoxToolingProvisioner};
use orq_desktops_1::desktops::desktop_host::{DesktopBoxes, DesktopHost};
use orq_desktops_1::desktops::voxl::ReadVoxlStatus;
use rt::Result;
use rt::events::Subscription;
use std::cell::RefCell;
use std::rc::Rc;

pub mod host;
pub mod tmux;

pub use host::BoxDesktopHost;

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

const NOT_CONNECTED: &str = "The VM is not connected right now; try again once it is back.";

/// A box whose `orq-agent` predates `unix` channels. The hub asks an outdated agent to update on every connect; one keeping processes alive for the
/// daemon (terminals, agent chats) defers the update until they have ended.
const AGENT_TOO_OLD: &str =
    "The VM's orq-agent is too old for desktops. It updates itself once the terminals and agent chats it keeps running in the VM have ended.";
const AGENT_TOO_OLD_HINT: &str = "Close (or let finish) this VM's terminals and agent chats, then open the desktop again; or recreate the VM.";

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
        todo!()
    }
}
#[async_trait(?Send)]
impl DesktopBoxes for BoxDesktops {
    fn host(&self, box_id: &str) -> Option<Rc<dyn DesktopHost>> {
        self.box_host(box_id).map(|host| host as Rc<dyn DesktopHost>)
    }
    async fn status(&self, box_id: &str) -> Result<DesktopHostStatus> {
        todo!()
    }
    async fn ensure(&self, box_id: &str, on_progress: Rc<dyn Fn(&str)>) -> Result<DesktopHostStatus> {
        todo!()
    }
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription {
        todo!()
    }
}
