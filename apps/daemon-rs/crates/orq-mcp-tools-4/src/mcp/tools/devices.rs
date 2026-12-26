//! Port of apps/daemon/src/mcp/tools/devices.ts
//!
//! Catalog family `devices` (devices spec §9): iOS simulators and Android emulators an agent chat leases and drives —
//! `list_devices`, `open_device`, `device_action`, `device_install`, `device_forward_port`, `close_device`. Chat-only (like the box
//! tools); the daemon advertises them only while the "Device simulators" plugin is on, agents may use devices and a platform is
//! enabled.
//!
//! - **Hosts.** `list_devices` lists the hosts this chat may use (a Hidden machine, or one with "Device simulators" off, is never
//!   mentioned); `open_device.host` names one of them, else placement picks (the owner's machines before rented ones).
//!
//! - **Leases.** A chat holds up to 3 devices, each exclusively; the daemon resolves the `device` handle (its key
//!   `<hostId>/<deviceId>`, or the lease id) among the calling chat's own leases only.
//! - **Control.** The user watches in the Device panel and may take over: input actions then fail `DEVICE_CONTROLLED_BY_USER`;
//!   read-only ones (snapshot, screenshot, logs, wait) still run.
//! - **Spend.** `open_device` raises a `devices` spend card only when it must rent a device host the owner's standing approval does
//!   not cover (its `scope` asks the daemon's pool for the plan; the card shows the host's $/h and the pool's caps, and pins what
//!   it rents: one card per host).
//! - **Port forwards.** Metro (8081) is forwarded by itself when the project runs it on another machine than the device;
//!   `device_forward_port` adds, lists and removes others.
//! - **Results** carry a `deviceRef` (`{device, leaseId?, screenshotId?, name?, action?, summary?}`) kept through slimming, so the
//!   chat row shows the device, its words ("Tapped “Search”") and a screenshot thumbnail after a reload, without the image in the
//!   transcript.
//!
//! Everything goes through `DaemonApi` (D-1): this module uses types and pure contracts only.
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::rc::Rc;

const DISABLED: &str = "Device simulators are not available right now. Ask the owner to turn the plugin on in Settings → Plugins.";
/// `read_device_tool_reference`'s caps on the row's words (longer ones would be dropped, not cut).
const REF_NAME_MAX: usize = 120;
const REF_SUMMARY_MAX: usize = 200;
const GB: f64 = 1_073_741_824.0;

fn list_devices() -> AnyOrquesterTool {
    todo!()
}

fn open_device() -> AnyOrquesterTool {
    todo!()
}

fn device_action() -> AnyOrquesterTool {
    todo!()
}

fn device_install() -> AnyOrquesterTool {
    todo!()
}

fn device_forward_port() -> AnyOrquesterTool {
    todo!()
}

fn close_device() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([
        list_devices(),
        open_device(),
        device_action(),
        device_install(),
        device_forward_port(),
        close_device(),
    ]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn devices_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
