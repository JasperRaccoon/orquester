//! Port of apps/daemon/src/devices/hosts/vphone/snapshot.ts: vphoned's flat `ui.tree` (`{count, elements: [{label, identifier, role,
//! value, frame:{x,y,width,height}, x, y, clickable, enabled, visible, traits}], pid, source, truncated}`, frames in screen points) as the
//! compact snapshot agents read elsewhere (agent-device's `@eN [role] "label"` lines), with each ref's frame kept so a later `tap @eN` lands
//! on the same element.
use indexmap::IndexMap;
use orq_api_5::api_pkg::DevicePoint;
use orq_devices_1::devices::host::DeviceRect;
use rt::json::{Map, Value};

/// One element of a `ui.tree` with a usable frame.
#[derive(Clone, Debug, PartialEq)]
pub struct VphoneUiElement {
    pub label: String,
    pub identifier: String,
    pub role: String,
    pub value: String,
    pub frame: DeviceRect,
    pub enabled: bool,
    pub clickable: bool,
}

/// A rendered screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VphoneSnapshot {
    pub text: String,
    /// `e1` → frame.
    pub refs: IndexMap<String, DeviceRect>,
    /// `e1` → element (selectors for `ui.tap_element` / `ui.wait`).
    pub elements: IndexMap<String, VphoneUiElement>,
}

/// UTF-16 units of a label shown.
const LABEL_MAX: usize = 80;

/// The elements of a `ui.tree` result that have a usable frame, in order.
pub fn parse_ui_tree(result: &Map<String, Value>) -> Vec<VphoneUiElement> {
    todo!()
}

/// One line per element: `@e3 [button] "About" id=com.apple.settings.general.about`.
pub fn render_snapshot(elements: &[VphoneUiElement], truncated: bool) -> VphoneSnapshot {
    todo!()
}

/// The center of a frame, in points.
pub fn frame_center(frame: &DeviceRect) -> DevicePoint {
    let round = |value: f64| rt::num::round(value * 100.0) / 100.0;
    DevicePoint { x: round(frame.x + frame.width / 2.0), y: round(frame.y + frame.height / 2.0) }
}
