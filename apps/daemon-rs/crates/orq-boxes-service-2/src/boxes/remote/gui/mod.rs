//! Port of apps/daemon/src/boxes/remote/gui/index.ts
//!
//! Chrome and the desktop stack inside Linux boxes, installed on demand for the box Browser and Desktop tabs. One installer per daemon
//! ([`create_box_gui_installer`]); call `forget(box_id)` when a box is destroyed.
pub mod installer;
pub mod probe;
pub mod scripts;
pub mod shared_run;
pub mod types;

pub use installer::create_box_gui_installer;
pub use types::{
    BoxBrowserRuntime, BoxGuiFeature, BoxGuiInstallOptions, BoxGuiInstaller, BoxGuiInstallerDeps, BoxGuiProgress, BoxGuiStatusOptions,
    BoxGuiUnavailableError, box_browser_installer,
};
