//! Port of apps/daemon/src/boxes/remote/gui/installer.ts
//!
//! The box GUI installer: probes a Linux box for Chrome and the desktop stack, installs what is missing (as root or through passwordless sudo, with
//! apt or dnf/yum), and checks Chrome's sandbox.
//!
//! Runs are memoized per (box, feature): concurrent callers share one run, a successful result is kept until `forget(box_id)`, a failed one is dropped
//! so the next call retries. A caller's signal aborts only its own wait; when the last waiter of a run leaves, the run is aborted too (the command in
//! the box gets SIGTERM; apt's `dpkg --configure -a` at the next run's start repairs an interrupted install). Commands carry deadlines (probe 1 min,
//! install 15 min, Chrome start 3 min).
use super::shared_run::SharedRun;
use super::types::{BoxBrowserRuntime, BoxGuiInstallOptions, BoxGuiInstaller, BoxGuiInstallerDeps, BoxGuiStatusOptions};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::DesktopHostStatus;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::Result;
use std::cell::RefCell;
use std::rc::Rc;

const PROBE_TIMEOUT_MS: i64 = 60_000;
const INSTALL_TIMEOUT_MS: i64 = 15 * 60_000;
const CHROME_START_TIMEOUT_MS: i64 = 3 * 60_000;
/// Lines of the install log a failure message ends with.
const TAIL_LINES: usize = 15;

const NOT_CONNECTED: &str = "The box is not connected right now.";
const NOT_CONNECTED_HINT: &str = "Wait for it to reconnect, then open the tab again.";

enum MemoEntry<T: Clone + 'static> {
    Run(Rc<SharedRun<T>>),
    Value(T),
}

/// The per-box memo of one feature's runs.
type FeatureMemo<T> = Rc<RefCell<IndexMap<String, MemoEntry<T>>>>;

/// The daemon's installer.
pub fn create_box_gui_installer(deps: BoxGuiInstallerDeps) -> Rc<dyn BoxGuiInstaller> {
    Rc::new(GuiInstaller { deps, desktops: Rc::default(), browsers: Rc::default() })
}

struct GuiInstaller {
    deps: BoxGuiInstallerDeps,
    desktops: FeatureMemo<DesktopHostStatus>,
    browsers: FeatureMemo<BoxBrowserRuntime>,
}
#[async_trait(?Send)]
impl BoxGuiInstaller for GuiInstaller {
    async fn desktop_status(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiStatusOptions) -> Result<DesktopHostStatus> {
        todo!()
    }
    async fn ensure_desktop(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<DesktopHostStatus> {
        todo!()
    }
    async fn ensure_browser(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<BoxBrowserRuntime> {
        todo!()
    }
    fn forget(&self, box_id: &str) {
        todo!()
    }
}
