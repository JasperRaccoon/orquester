//! Port of apps/daemon/src/devices/toolchain/macos.ts: what an Apple Silicon Mac's Android host installs for itself beside the SDK
//! (tailnet machines spec §4.4 item 2), pinned and checksummed, under its device dir: no sudo, no Homebrew needed.
//!
//! - Java for the SDK tools (sdkmanager, avdmanager need 17 or newer): Eclipse Temurin's 17 JRE for macOS aarch64, used only when
//!   the Mac has no Java 17+ of its own (`/usr/libexec/java_home`).
//! - ffmpeg with libx264 for the hub's streams: Martin Riedl's static macOS arm64 build of FFmpeg 9.1 (GPL, `--enable-libx264`,
//!   ad-hoc signed), used only when no ffmpeg with libx264 is on the Mac's PATH (Homebrew's is in `/opt/homebrew/bin`).
//!
//! Both arrive with `curl`, so macOS sets no quarantine on them.
use super::android_sdk::failure;
use orq_devices_1::devices::android::exec::{ExecOptions, ExecResult};
use orq_devices_1::devices::android::executor::DeviceExecutor;
use orq_devices_1::devices::toolchain::download::{DownloadOptions, PinnedDownload};
use rt::abort::AbortSignal;
use rt::path::posix;
use rt::uri::decode_uri_component;
use rt::url::Url;
use rt::{Env, Error};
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

impl MacInstallDeps {
    async fn exec(&self, command: &str, args: &[&str], timeout_ms: i64) -> rt::Result<ExecResult> {
        let options = ExecOptions { env: Some(self.env.clone()), signal: Some(self.signal.clone()), timeout_ms: Some(timeout_ms), ..Default::default() };
        (self.executor.exec())(command.to_owned(), args.iter().map(|arg| (*arg).to_owned()).collect(), options).await
    }
    async fn download(&self, file: PinnedDownload, archive: &str) -> rt::Result<()> {
        (self.executor.download())(file, archive.to_owned(), DownloadOptions { signal: self.signal.clone(), on_progress: None }).await
    }
}

/// Download, verify and unpack the pinned JRE to [`mac_jre_home`]; answers `JAVA_HOME`.
pub async fn install_mac_jre(deps: &MacInstallDeps) -> rt::Result<String> {
    let x = &deps.executor;
    let PinnedJre { download, dir, .. } = TEMURIN_JRE_MAC_ARM64;
    let file_name = posix::basename(&decode_uri_component(Url::parse(&download.url)?.pathname())?);
    let archive = posix::join(&[&deps.downloads, &file_name]);
    deps.download(download, &archive).await?;
    let jre = posix::join(&[&deps.root, "jre"]);
    let staging = posix::join(&[&deps.root, ".staging-jre"]);
    x.remove(&staging).await?;
    x.mkdir(&staging, None).await?;
    let unpacked = async {
        let untar = deps.exec("/usr/bin/tar", &["-xzf", &archive, "-C", &staging], 5 * 60_000).await?;
        if untar.exit_code != 0 {
            return Err(Error::new(format!("Unpacking Java failed: {}", failure(&untar))));
        }
        if !x.exists(&posix::join(&[&staging, dir, "Contents", "Home", "bin", "java"])).await? {
            return Err(Error::new("The Java archive has no Contents/Home/bin/java."));
        }
        // One JRE at a time: an older pin's goes.
        x.remove(&jre).await?;
        x.mkdir(&jre, None).await?;
        x.rename(&posix::join(&[&staging, dir]), &posix::join(&[&jre, dir])).await
    }
    .await;
    x.remove(&staging).await?;
    unpacked?;
    x.remove(&archive).await?;
    let home = mac_jre_home(&deps.root);
    let check = deps.exec(&posix::join(&[&home, "bin", "java"]), &["-version"], 60_000).await?;
    if check.exit_code != 0 {
        return Err(Error::new(format!("The installed Java does not run: {}", failure(&check))));
    }
    Ok(home)
}

/// Download, verify and unpack the pinned ffmpeg into [`mac_ffmpeg_bin_dir`], then check its libx264.
pub async fn install_mac_ffmpeg(deps: &MacInstallDeps) -> rt::Result<()> {
    let x = &deps.executor;
    let archive = posix::join(&[&deps.downloads, &format!("ffmpeg-{}-macos-arm64.zip", FFMPEG_MAC_ARM64.version)]);
    deps.download(FFMPEG_MAC_ARM64.download, &archive).await?;
    let bin = mac_ffmpeg_bin_dir(&deps.root);
    let ffmpeg = posix::join(&[&bin, "ffmpeg"]);
    let staging = posix::join(&[&deps.root, ".staging-ffmpeg"]);
    x.remove(&staging).await?;
    x.mkdir(&staging, None).await?;
    let unpacked = async {
        let unzip = deps.exec("/usr/bin/unzip", &["-q", "-o", &archive, "-d", &staging], 5 * 60_000).await?;
        if unzip.exit_code != 0 {
            return Err(Error::new(format!("Unpacking ffmpeg failed: {}", failure(&unzip))));
        }
        let unpacked = posix::join(&[&staging, "ffmpeg"]);
        if !x.exists(&unpacked).await? {
            return Err(Error::new("The ffmpeg archive has no ffmpeg binary."));
        }
        deps.exec("/bin/chmod", &["755", &unpacked], 30_000).await?;
        x.mkdir(&bin, None).await?;
        x.remove(&ffmpeg).await?;
        x.rename(&unpacked, &ffmpeg).await
    }
    .await;
    x.remove(&staging).await?;
    unpacked?;
    x.remove(&archive).await?;
    let encoders = deps.exec(&ffmpeg, &["-hide_banner", "-encoders"], 60_000).await?;
    if encoders.exit_code != 0 || !rt::re!(r"\blibx264\b").test(&encoders.stdout) {
        return Err(Error::new(format!("The installed ffmpeg does not run with libx264: {}", failure(&encoders))));
    }
    Ok(())
}
