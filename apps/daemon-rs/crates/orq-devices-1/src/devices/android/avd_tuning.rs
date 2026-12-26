//! Port of apps/daemon/src/devices/android/avd-tuning.mjs: AVD tuning for local and box hosts. The device-cache workflow embeds
//! the JavaScript file's own text (`rt::assets`: `devices/android/avd-tuning.mjs`) and runs it on its runner, so the two must
//! keep giving the same results.
use super::avd_config::AvdHardware;
use indexmap::IndexMap;

/// Parse `key=value` lines (order kept).
pub fn parse_ini(text: &str) -> IndexMap<String, String> {
    todo!()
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
    todo!()
}

/// A display cutout spec in pixels of a panel of `density` (`dumpsys display`'s `cutoutSpec`, e.g.
/// `m 581.5,86.5 a 42,42 0 0 0 -84,0 42,42 0 0 0 84,0 z @left`) re-expressed in dp (`@dp`): every length divided by
/// `density / 160`; arc rotations and flags, commands and position markers kept. `None` for an empty spec or one already in dp.
pub fn cutout_spec_in_dp(spec: &str, density: f64) -> Option<String> {
    todo!()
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
    todo!()
}

/// Whether placeholders avdmanager 22 leaves behind are there; none may survive the patch.
pub fn has_avd_placeholders(text: &str) -> bool {
    todo!()
}
