//! Port of apps/daemon/src/devices/hosts/vphone/agent-actions.ts: `device_action` on a vphone research VM (`DeviceHost::perform_action`),
//! mapped onto vphoned RPCs (`Skills/vphone-guest-control/references/rpc-methods.md` in vphone-cli; coordinates are screen points):
//!
//! | action | vphoned |
//! |---|---|
//! | snapshot | `ui.tree` → `@eN [role] "label"` lines, refs kept per lease |
//! | tap / long_press | ref: `ui.tap_element {identifier}` when the id is unique, else `input.tap` at the frame's center; x/y: `input.tap` / `input.long_press` |
//! | fill / type | tap the ref, then `input.type`; `input.type` |
//! | press | `input.button` (home, power, volume-up/-down), `input.key return` |
//! | swipe / scroll | `input.swipe {x1,y1,x2,y2}` |
//! | open_app / close_app / open_url | `apps.launch` / `apps.terminate` / `apps.open_url` |
//! | screenshot / logs / wait / location | `screen.screenshot` / `logs.syslog` / `ui.wait` / `location.set` |
//!
//! `rotate`, `appearance` and `permissions` have no safe vphoned equivalent and are refused with a clear error. No **force** method is ever
//! called (the client refuses them too).
use super::guest_client::VphoneCallOptions;
use super::snapshot::VphoneSnapshot;
use async_trait::async_trait;
use orq_api_5::api_pkg::{DevicePressKey, DeviceScreen};
use orq_devices_1::devices::host::{DeviceActionOutcome, DeviceActionRequest};
use rt::abort::AbortSignal;
use rt::json::{Map, Value};
use std::rc::Rc;

/// A screen's size in points (portrait).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VphoneScreenSize {
    pub width: f64,
    pub height: f64,
}
impl From<&DeviceScreen> for VphoneScreenSize {
    fn from(screen: &DeviceScreen) -> Self {
        Self { width: screen.width, height: screen.height }
    }
}

/// What an action needs from the VM and its lease.
#[async_trait(?Send)]
pub trait VphoneActionTarget {
    async fn call(&self, method: &str, params: Map<String, Value>, options: VphoneCallOptions) -> rt::Result<Map<String, Value>>;
    /// The screen in points (portrait), when known.
    fn screen(&self) -> Option<VphoneScreenSize>;
    /// The lease's last snapshot.
    fn snapshot(&self) -> Option<Rc<VphoneSnapshot>>;
    fn set_snapshot(&self, snapshot: Rc<VphoneSnapshot>);
}

const SNAPSHOT_MAX_ELEMENTS: i64 = 400;
const LOG_MAX_LINES: i64 = 300;
/// UTF-16 units.
const LOG_TEXT_MAX: usize = 40_000;
/// A screen size to aim directional swipes at when the VM did not report one.
const FALLBACK_SCREEN: VphoneScreenSize = VphoneScreenSize { width: 402.0, height: 874.0 };

/// How a key is pressed.
struct Press {
    method: &'static str,
    name: &'static str,
    twice: bool,
}
const fn press_of(key: DevicePressKey) -> Option<Press> {
    let (method, name, twice) = match key {
        DevicePressKey::Home => ("input.button", "home", false),
        DevicePressKey::Lock => ("input.button", "power", false),
        DevicePressKey::VolumeUp => ("input.button", "volume-up", false),
        DevicePressKey::VolumeDown => ("input.button", "volume-down", false),
        DevicePressKey::Enter => ("input.key", "return", false),
        // iPhones without a Home button open the switcher with a double Home press too.
        DevicePressKey::AppSwitch => ("input.button", "home", true),
        DevicePressKey::Back => return None,
    };
    Some(Press { method, name, twice })
}

/// Run one validated action.
pub async fn perform_vphone_action(target: &dyn VphoneActionTarget, action: &DeviceActionRequest, signal: &AbortSignal) -> rt::Result<DeviceActionOutcome> {
    todo!()
}
