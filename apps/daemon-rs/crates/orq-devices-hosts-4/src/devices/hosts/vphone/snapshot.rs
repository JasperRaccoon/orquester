//! Port of apps/daemon/src/devices/hosts/vphone/snapshot.ts: vphoned's flat `ui.tree` (`{count, elements: [{label, identifier, role,
//! value, frame:{x,y,width,height}, x, y, clickable, enabled, visible, traits}], pid, source, truncated}`, frames in screen points) as the
//! compact snapshot agents read elsewhere (agent-device's `@eN [role] "label"` lines), with each ref's frame kept so a later `tap @eN` lands
//! on the same element.
use indexmap::IndexMap;
use orq_api_5::api_pkg::DevicePoint;
use orq_devices_1::devices::host::DeviceRect;
use rt::json::{Map, Value};
use rt::str16;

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
    let elements = result.get("elements").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let element = |entry: &Value| {
        let record = entry.as_object()?;
        let frame = frame_of(record.get("frame"))?;
        let text = |key: &str| str16::trim(record.get(key).and_then(Value::as_str).unwrap_or_default()).to_owned();
        let role = text("role");
        Some(VphoneUiElement {
            label: text("label"),
            identifier: text("identifier"),
            role: if role.is_empty() { "element".to_owned() } else { role },
            value: text("value"),
            frame,
            enabled: record.get("enabled") != Some(&Value::Bool(false)),
            clickable: record.get("clickable") == Some(&Value::Bool(true)),
        })
    };
    elements.iter().filter_map(element).collect()
}

fn frame_of(value: Option<&Value>) -> Option<DeviceRect> {
    let record = value?.as_object()?;
    let finite = |key: &str| record.get(key).and_then(rt::json::num).filter(|value| value.is_finite());
    let (x, y, width, height) = (finite("x")?, finite("y")?, finite("width")?, finite("height")?);
    (width > 0.0 && height > 0.0).then_some(DeviceRect { x, y, width, height })
}

fn quote(text: &str) -> String {
    if str16::len(text) > LABEL_MAX { rt::json::quote(&format!("{}…", str16::slice(text, 0, LABEL_MAX as i64 - 1))) } else { rt::json::quote(text) }
}

/// One line per element: `@e3 [button] "About" id=com.apple.settings.general.about`.
pub fn render_snapshot(elements: &[VphoneUiElement], truncated: bool) -> VphoneSnapshot {
    let mut refs = IndexMap::new();
    let mut by_ref = IndexMap::new();
    let mut lines = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let ref_ = format!("e{}", index + 1);
        let mut line = format!("@{ref_} [{}]", element.role);
        refs.insert(ref_.clone(), element.frame);
        by_ref.insert(ref_, element.clone());
        if !element.label.is_empty() {
            line += &format!(" {}", quote(&element.label));
        }
        if !element.identifier.is_empty() && element.identifier != element.label {
            line += &format!(" id={}", element.identifier);
        }
        if !element.value.is_empty() && element.value != element.label {
            line += &format!(" value={}", quote(&element.value));
        }
        if !element.enabled {
            line += " (disabled)";
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push("(no accessible elements on screen; take a screenshot)".to_owned());
    }
    if truncated {
        lines.push("(more elements were cut off)".to_owned());
    }
    VphoneSnapshot { text: lines.join("\n"), refs, elements: by_ref }
}

/// The center of a frame, in points.
pub fn frame_center(frame: &DeviceRect) -> DevicePoint {
    let round = |value: f64| rt::num::round(value * 100.0) / 100.0;
    DevicePoint { x: round(frame.x + frame.width / 2.0), y: round(frame.y + frame.height / 2.0) }
}
