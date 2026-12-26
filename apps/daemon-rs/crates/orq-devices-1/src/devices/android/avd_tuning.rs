//! Port of apps/daemon/src/devices/android/avd-tuning.mjs: AVD tuning for local and box hosts. The device-cache workflow embeds
//! the JavaScript file's own text (`rt::assets`: `devices/android/avd-tuning.mjs`) and runs it on its runner, so the two must
//! keep giving the same results.
use super::avd_config::AvdHardware;
use indexmap::IndexMap;
use rt::{Error, num, str16};

/// Parse `key=value` lines (order kept).
pub fn parse_ini(text: &str) -> IndexMap<String, String> {
    let mut map = IndexMap::new();
    for line in rt::re!(r"\r?\n").split(text) {
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.is_empty() || str16::trim_start(line).starts_with('#') {
            continue;
        }
        map.insert(str16::trim(key).to_owned(), str16::trim(value).to_owned());
    }
    map
}

fn serialize_ini(map: &IndexMap<String, String>) -> String {
    let lines: Vec<String> = map.iter().map(|(key, value)| format!("{key}={value}")).collect();
    format!("{}\n", lines.join("\n"))
}

fn scale_length(value: &str, factor: f64) -> String {
    let n = num::number(value);
    if !n.is_finite() || n <= 0.0 {
        return value.to_owned(); // 0 and -1 (unset) stay
    }
    num::to_string(num::max(1.0, num::round(n * factor)))
}

/// `hw.sensor.hinge.areas`: `x-y-w-h` per hinge, comma-separated.
fn scale_hinge_areas(value: &str, sx: f64, sy: f64) -> String {
    let areas: Vec<String> = value
        .split(',')
        .map(|area| {
            let area = str16::trim(area);
            let parts: Vec<&str> = area.split('-').collect();
            let [x, y, w, h] = parts[..] else { return area.to_owned() };
            if parts.iter().any(|part| !rt::re!(r"^\d+$").test(part)) {
                return area.to_owned();
            }
            let side = |length: &str, factor: f64| {
                let n = num::number(length);
                if n > 0.0 { num::max(1.0, num::round(n * factor)) } else { 0.0 }
            };
            [num::round(num::number(x) * sx), num::round(num::number(y) * sy), side(w, sx), side(h, sy)].map(num::to_string).join("-")
        })
        .collect();
    areas.join(", ")
}

/// The options of [`patch_avd_config`].
#[derive(Clone, Copy, Debug)]
pub struct TuneAvdOptions<'a> {
    pub name: &'a str,
    pub hardware: &'a AvdHardware,
    pub gpu_mode: &'a str,
}

/// The tuned `config.ini`: placeholders replaced, the framebuffer set (foldable geometry scaled with it), Orquester's hardware
/// choices applied. Keys it does not set stay as avdmanager wrote them.
pub fn patch_avd_config(text: &str, options: TuneAvdOptions<'_>) -> String {
    let mut config = parse_ini(text);
    let TuneAvdOptions { name, hardware, gpu_mode } = options;
    let factor = |key: &str, tuned: i64| {
        let original = config.get(key).map_or(f64::NAN, |value| num::number(value));
        if original > 0.0 { tuned as f64 / original } else { 1.0 }
    };
    let (sx, sy) = (factor("hw.lcd.width", hardware.width), factor("hw.lcd.height", hardware.height));
    for (key, value) in &mut config {
        if rt::re!(r"^hw\.displayRegion\.\d+\.\d+\.(width|xOffset)$").test(key) {
            *value = scale_length(value, sx);
        } else if rt::re!(r"^hw\.displayRegion\.\d+\.\d+\.(height|yOffset)$").test(key) {
            *value = scale_length(value, sy);
        } else if key == "hw.sensor.hinge.areas" {
            *value = scale_hinge_areas(value, sx, sy);
        }
    }
    config.shift_remove("disk.dataPartition.path");
    let set: &[(&str, &str)] = &[
        ("avd.id", name),
        ("avd.name", name),
        ("disk.dataPartition.size", "6G"),
        ("firstboot.bootFromDownloadableSnapshot", "no"),
        ("firstboot.bootFromLocalSnapshot", "yes"),
        ("firstboot.saveToLocalSnapshot", "yes"),
        ("fastboot.forceColdBoot", "no"),
        ("fastboot.forceFastBoot", "yes"),
        ("hw.audioInput", "no"),
        ("hw.audioOutput", "no"),
        ("hw.camera.back", "none"),
        ("hw.camera.front", "none"),
        ("hw.cpu.ncore", "2"),
        ("hw.ramSize", "2048"),
        ("hw.gpu.enabled", "yes"),
        ("hw.gpu.mode", gpu_mode),
        ("hw.keyboard", "yes"),
        ("hw.lcd.width", &hardware.width.to_string()),
        ("hw.lcd.height", &hardware.height.to_string()),
        ("hw.lcd.density", &hardware.density.to_string()),
        ("hw.initialOrientation", "portrait"),
        ("hw.sdCard", "no"),
        ("sdcard.size", "0"),
        ("showDeviceFrame", "no"),
        ("PlayStore.enabled", "no"),
    ];
    for (key, value) in set {
        config.insert((*key).to_owned(), (*value).to_owned());
    }
    serialize_ini(&config)
}

/// A display cutout spec in pixels of a panel of `density` (`dumpsys display`'s `cutoutSpec`, e.g.
/// `m 581.5,86.5 a 42,42 0 0 0 -84,0 42,42 0 0 0 84,0 z @left`) re-expressed in dp (`@dp`): every length divided by
/// `density / 160`; arc rotations and flags, commands and position markers kept. `None` for an empty spec or one already in dp.
pub fn cutout_spec_in_dp(spec: &str, density: f64) -> Option<String> {
    let text = str16::trim(spec);
    if text.is_empty() || rt::re!(r"@dp\b").test(text) || density.is_nan() || density <= 0.0 {
        return None;
    }
    let (path, markers) = match text.find('@') {
        Some(at) => (&text[..at], str16::trim(&text[at..])),
        None => (text, ""),
    };
    let factor = 160.0 / density;
    let mut out: Vec<String> = Vec::new();
    let mut command = "";
    let mut index = 0;
    for token in rt::re!(r"[A-Za-z]|-?(?:\d+\.?\d*|\.\d+)(?:e-?\d+)?", "g").match_strs(path) {
        if rt::re!(r"^[A-Za-z]$").test(token) {
            command = token;
            index = 0;
            out.push(token.to_owned());
            continue;
        }
        // Arcs: rx ry rotation large-arc sweep x y: only lengths scale.
        let keep = command.eq_ignore_ascii_case("a") && [2, 3, 4].contains(&(index % 7));
        out.push(if keep { token.to_owned() } else { num::to_string(num::round(num::number(token) * factor * 1000.0) / 1000.0) });
        index += 1;
    }
    let markers = if markers.is_empty() { String::new() } else { format!("{markers} ") };
    Some(format!("{} {markers}@dp", out.join(" ")))
}

/// The guest command that prints the cutout rect SystemUI sizes the hole's window by (in pixels, like the cutout).
pub const CUTOUT_RECT_LOOKUP: &str = "cmd overlay lookup android android:string/config_mainBuiltInDisplayCutoutRectApproximation";
/// The guest command that prints whether the cutout is drawn filled (`true`: without it no hole is drawn).
pub const CUTOUT_FILL_LOOKUP: &str = "cmd overlay lookup android android:bool/config_fillMainBuiltInDisplayCutout";

/// The argument of [`cutout_overlay_plan`].
#[derive(Clone, Copy, Debug)]
pub struct CutoutOverlayInput<'a> {
    /// [`cutout_spec_in_dp`]'s answer.
    pub dp: &'a str,
    /// What [`CUTOUT_RECT_LOOKUP`] printed.
    pub rect: &'a str,
    /// What [`CUTOUT_FILL_LOOKUP`] printed.
    pub fill: &'a str,
    pub density: f64,
    /// `cmd overlay list`.
    pub overlay_list: &'a str,
}

/// The guest commands of [`cutout_overlay_plan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutoutOverlayPlan {
    pub fabricate: Vec<String>,
    pub disable: Vec<String>,
    pub enable: Vec<String>,
}

/// The guest commands (as root, run in order: fabricate all, disable, enable all) that carry a display cutout in dp: `OrqCutout`
/// with `dp` (no `'`), `OrqCutoutRect` with the rect approximation re-expressed in dp, `OrqCutoutFill` when the image fills the
/// hole; the device emulation overlays enabled in `overlay_list` are disabled. An error for a `dp` with a `'`.
pub fn cutout_overlay_plan(input: CutoutOverlayInput<'_>) -> rt::Result<CutoutOverlayPlan> {
    if input.dp.contains('\'') {
        return Err(Error::new("unexpected cutout spec"));
    }
    let looked = |text: &str| rt::re!(r"^@\S+ -> ").replace(str16::trim(text), "");
    let rect = cutout_spec_in_dp(&looked(input.rect), input.density);
    let mut overlays = vec![("OrqCutout", "string/config_mainBuiltInDisplayCutout", format!("0x03 '{}'", input.dp))];
    if let Some(rect) = rect.filter(|rect| !rect.contains('\'')) {
        overlays.push(("OrqCutoutRect", "string/config_mainBuiltInDisplayCutoutRectApproximation", format!("0x03 '{rect}'")));
    }
    if looked(input.fill) == "true" {
        overlays.push(("OrqCutoutFill", "bool/config_fillMainBuiltInDisplayCutout", "0x12 0xffffffff".to_owned()));
    }
    let emulation = input.overlay_list.split('\n').filter_map(|line| rt::re!(r"^\s*\[x\]\s+(com\.android\.internal\.emulation\.[A-Za-z0-9_.]+)").exec(line)?.get(1));
    Ok(CutoutOverlayPlan {
        fabricate: overlays.iter().map(|(name, resource, value)| format!("cmd overlay fabricate --target android --name {name} android:{resource} {value}")).collect(),
        disable: emulation.map(|name| format!("cmd overlay disable {name}")).collect(),
        enable: overlays.iter().map(|(name, ..)| format!("cmd overlay enable com.android.shell:{name}")).collect(),
    })
}

/// Whether placeholders avdmanager 22 leaves behind are there; none may survive the patch.
pub fn has_avd_placeholders(text: &str) -> bool {
    rt::re!(r"=<(build|temp)>").test(text)
}
