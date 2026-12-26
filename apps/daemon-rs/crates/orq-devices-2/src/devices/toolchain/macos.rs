//! Port of apps/daemon/src/devices/toolchain/macos.ts: what an Apple Silicon Mac's Android host installs for itself beside the SDK
//! (tailnet machines spec §4.4 item 2), pinned and checksummed, under its device dir: no sudo, no Homebrew needed.
//!
//! - Java for the SDK tools (sdkmanager, avdmanager need 17 or newer): Eclipse Temurin's 17 JRE for macOS aarch64, used only when
//!   the Mac has no Java 17+ of its own (`/usr/libexec/java_home`).
//! - ffmpeg with libx264 for the hub's streams: Martin Riedl's static macOS arm64 build of FFmpeg 9.1 (GPL, `--enable-libx264`,
//!   ad-hoc signed), used only when no ffmpeg with libx264 is on the Mac's PATH (Homebrew's is in `/opt/homebrew/bin`).
//!
//! Both arrive with `curl`, so macOS sets no quarantine on them.
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::toolchain::download::PinnedDownload;
use rt::Env;
use rt::abort::AbortSignal;
use rt::path::posix;
use std::borrow::Cow;
use std::rc::Rc;

/// The type of [`TEMURIN_JRE_MAC_ARM64`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedJre {
    pub download: PinnedDownload,
    pub version: &'static str,
    /// The archive's top directory (`<dir>/Contents/Home` is `JAVA_HOME`).
    pub dir: &'static str,
}

/// Temurin 17.0.21.1+2 JRE, macOS aarch64 (the SHA-256 Adoptium publishes beside it).
pub const TEMURIN_JRE_MAC_ARM64: PinnedJre = PinnedJre {
    download: PinnedDownload {
        url: Cow::Borrowed("https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.21.1%2B2/OpenJDK17U-jre_aarch64_mac_hotspot_17.0.21.1_2.tar.gz"),
        sha256: Cow::Borrowed("398046289ca1acef2d3800d74c55a31f08b2fee32a17ee7c1c4e4ad7489f8311"),
        size: Some(42_828_495),
    },
    version: "17.0.21.1+2",
    dir: "jdk-17.0.21.1+2-jre",
};

/// The type of [`FFMPEG_MAC_ARM64`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedFfmpeg {
    pub download: PinnedDownload,
    pub version: &'static str,
}

/// FFmpeg 9.1 for macOS arm64 (static; libx264), a zip holding the one `ffmpeg` binary (the SHA-256 the build page publishes).
pub const FFMPEG_MAC_ARM64: PinnedFfmpeg = PinnedFfmpeg {
    download: PinnedDownload {
        url: Cow::Borrowed("https://ffmpeg.martin-riedl.de/download/macos/arm64/1795207104_9.1/ffmpeg.zip"),
        sha256: Cow::Borrowed("1f66e9a690a7f1c9e60b012379f8869c11818d1797f45b21dbb2f2564ba61ae1"),
        size: Some(28_623_086),
    },
    version: "9.1",
};

/// Where the pinned JRE lives under a device root: `JAVA_HOME`.
pub fn mac_jre_home(root: &str) -> String {
    posix::join(&[root, "jre", TEMURIN_JRE_MAC_ARM64.dir, "Contents", "Home"])
}

/// The dir the pinned ffmpeg is put in (first on the Mac host's PATH).
pub fn mac_ffmpeg_bin_dir(root: &str) -> String {
    posix::join(&[root, "ffmpeg", "bin"])
}

/// What the two installers need.
#[derive(Clone)]
pub struct MacInstallDeps {
    pub executor: Rc<dyn DeviceExecutor>,
    /// The device root (`<root>/jre`, `<root>/ffmpeg`).
    pub root: String,
    /// Kept downloads (`<root>/cache/downloads`).
    pub downloads: String,
    pub env: Env,
    pub signal: AbortSignal,
}

/// Download, verify and unpack the pinned JRE to [`mac_jre_home`]; answers `JAVA_HOME`.
pub async fn install_mac_jre(deps: &MacInstallDeps) -> rt::Result<String> {
    todo!()
}

/// Download, verify and unpack the pinned ffmpeg into [`mac_ffmpeg_bin_dir`], then check its libx264.
pub async fn install_mac_ffmpeg(deps: &MacInstallDeps) -> rt::Result<()> {
    todo!()
}
