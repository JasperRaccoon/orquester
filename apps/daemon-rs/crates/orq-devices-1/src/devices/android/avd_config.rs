//! Port of apps/daemon/src/devices/android/avd-config.ts: per-profile AVD hardware and the `config.ini` patch (spikes §2).
//! `avdmanager create avd` writes the device definition's config with placeholders (`avd.id=<build>`, `avd.name=<build>`,
//! `disk.dataPartition.path=<temp>`) and desktop defaults; [`patch_avd_config`] replaces them with Orquester's tuned values: a
//! smaller framebuffer of the real screen's aspect (streaming cost grows with pixels: 720p is the measured sweet spot),
//! 2 GB / 2 cores, `swangle_indirect`, no cameras or audio, a hardware keyboard. Foldables keep their hinge and display-region
//! geometry, scaled with the framebuffer, so postures work through serve-emu's `api/fold`.
use super::avd_tuning::{self, TuneAvdOptions};
use super::emulator::EMULATOR_GPU_MODE;
use indexmap::IndexMap;
use rt::num;
use orq_api_5::api_pkg::{DeviceProfile, DeviceScreen};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

pub use super::avd_tuning::{CUTOUT_FILL_LOOKUP, CUTOUT_RECT_LOOKUP, CutoutOverlayInput, CutoutOverlayPlan, cutout_overlay_plan, cutout_spec_in_dp, has_avd_placeholders, parse_ini};

/// Bump when the patch (`avd_tuning.rs` and its `.mjs`) or the hardware table below changes: AVDs and golden snapshots made before
/// are made again (lazily, on the profile's next open). 2: every framebuffer keeps its device's real aspect and dp size, and
/// golden snapshots carry the device's display cutout in dp ([`cutout_spec_in_dp`]). 3: with its rect approximation and fill, so
/// the camera hole is drawn whole.
pub const AVD_CONFIG_VERSION: i64 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AvdHardware {
    /// `avdmanager create avd --device`.
    pub device: String,
    /// Framebuffer, portrait as the device stands up, in pixels.
    pub width: i64,
    pub height: i64,
    /// `hw.lcd.density`.
    pub density: i64,
}

/// Tuned framebuffers, by profile id: the device's real resolution scaled to about 720 px across, keeping its aspect, its
/// orientation as avdmanager defines it, and its dp size (the density scales with the pixels). The system image's display cutout
/// is defined in pixels of the real panel, so golden snapshots re-express it in dp ([`cutout_spec_in_dp`]): the camera hole then
/// sits where the real device has it.
pub static AVD_HARDWARE: LazyLock<IndexMap<&'static str, AvdHardware>> = LazyLock::new(|| {
    [
        // Pixel 9 1080×2424 @420 → ×⅔: 411×923 dp.
        ("pixel-9", "pixel_9", 720, 1616, 280),
        // Pixel Tablet 2560×1600 @320, landscape-native → half: 1280×800 dp.
        ("pixel-tablet", "pixel_tablet", 1280, 800, 160),
        // Pixel Fold inner 2208×1840 @420 (cover 1080×2092) → half.
        ("pixel-fold", "pixel_fold", 1104, 920, 210),
        // Galaxy S26 1080×2340, S26+/Ultra 1440×3120: the same 9:19.5 aspect, Pixel 9's dp width.
        ("galaxy-s26", "pixel_9", 720, 1560, 280),
        ("galaxy-s26-plus", "pixel_9", 720, 1560, 280),
        ("galaxy-s26-ultra", "pixel_9", 720, 1560, 280),
        // Z Fold8 inner 1828×2448 with a narrow cover screen (the 7.6" fold-in's left region).
        ("galaxy-z-fold8", "7.6in Foldable", 914, 1224, 240),
        // Z Flip8 1080×2520, horizontal hinge (the 6.7" fold-in).
        ("galaxy-z-flip8", "6.7in Foldable", 720, 1680, 280),
    ]
    .into_iter()
    .map(|(id, device, width, height, density)| (id, AvdHardware { device: device.into(), width, height, density }))
    .collect()
});

/// A profile's hardware (by its `id`): the table's, else its `avd_device` at 720×1280 @320.
pub fn avd_hardware(profile: &DeviceProfile) -> AvdHardware {
    AVD_HARDWARE.get(profile.id.as_str()).cloned().unwrap_or_else(|| AvdHardware {
        device: profile.avd_device.clone().unwrap_or_else(|| "pixel_9".into()),
        width: 720,
        height: 1280,
        density: 320,
    })
}

/// The AVD's name (the panel matches `orq-galaxy-…` names to the Samsung models).
pub fn avd_name(profile_id: &str) -> String {
    format!("orq-{profile_id}")
}

/// The screen a lease reports: dp and the pixel scale.
pub fn avd_screen(hardware: &AvdHardware) -> DeviceScreen {
    let scale = hardware.density as f64 / 160.0;
    DeviceScreen { width: num::round(hardware.width as f64 / scale), height: num::round(hardware.height as f64 / scale), scale }
}

/// Hash of what makes an AVD and its snapshot: a change makes both again.
pub fn avd_config_hash(profile_id: &str, hardware: &AvdHardware, system_image: &str) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Identity<'a> {
        v: i64,
        profile_id: &'a str,
        hardware: &'a AvdHardware,
        system_image: &'a str,
    }
    let identity = Identity { v: AVD_CONFIG_VERSION, profile_id, hardware, system_image };
    rt::crypto::sha256_hex(rt::json::stringify(&identity))[..16].to_owned()
}

/// The options of [`patch_avd_config`].
#[derive(Clone, Copy, Debug)]
pub struct PatchAvdOptions<'a> {
    pub name: &'a str,
    pub hardware: &'a AvdHardware,
}

/// The tuned `config.ini`: placeholders replaced, the framebuffer set (foldable geometry scaled with it), Orquester's hardware
/// choices applied with [`EMULATOR_GPU_MODE`]. Keys it does not set stay as avdmanager wrote them. The logic is `avd_tuning.rs`,
/// whose JavaScript original the device-cache workflow runs too.
pub fn patch_avd_config(text: &str, options: PatchAvdOptions<'_>) -> String {
    avd_tuning::patch_avd_config(text, TuneAvdOptions { name: options.name, hardware: options.hardware, gpu_mode: EMULATOR_GPU_MODE })
}

#[cfg(test)]
#[path = "avd_config_test.rs"]
mod avd_config_test;
