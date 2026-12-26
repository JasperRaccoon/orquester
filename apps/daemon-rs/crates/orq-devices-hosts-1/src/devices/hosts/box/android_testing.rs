//! Port of apps/daemon/src/devices/hosts/box/android-testing.ts: a fake Linux box for Android box-host tests.
//! `local_box_connection()` (box ops run on this machine) over a throwaway device root holding a scripted SDK and tools that behave
//! like the real ones where the host looks: `emulator` starts a `qemu-system-x86_64` process (a copy of `sleep`) and records its
//! arguments and `DISPLAY` (with `-gpu host` it logs the real emulator's renderer failure when told to, and lives on unbooted as the
//! real one does); `adb` answers `sys.boot_completed`, `emu kill` and the rest; the hub CLI serves `/healthz` and a token-gated
//! `/api/devices` and publishes its 0600 state file; agent-device starts a detached daemon with `daemon.json`. The probe's answer is
//! canned (KVM, ffmpeg and Java need not exist here). For tests only.
pub use super::local_namespace::IsolatedDeviceBoxProvider;
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use std::cell::RefCell;
use std::rc::Rc;

rt::string_enum! {
    /// [`FakeLinuxBoxOptions::cache_avds`].
    pub enum FakeCacheAvds {
        /// The cache script's markers, the GPU mode `cache_gpu` recorded.
        Tuned = "tuned",
        /// An older cache's untuned 1080p AVD without markers.
        Legacy = "legacy",
    }
}
rt::string_enum! {
    /// [`FakeLinuxBoxOptions::kvm`].
    pub enum FakeBoxKvm {
        Direct = "direct",
        Sg = "sg",
        Missing = "missing",
    }
}
rt::string_enum! {
    /// [`FakeLinuxBoxOptions::ffmpeg`].
    pub enum FakeBoxFfmpeg {
        Libx264 = "libx264",
        Missing = "missing",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FakeLinuxBoxOptions {
    /// How the restored AVDs were made (absent: `tuned`).
    pub cache_avds: Option<FakeCacheAvds>,
    /// The GPU mode a tuned cache recorded (absent: `swiftshader_indirect`).
    pub cache_gpu: Option<String>,
    /// The public remote filesystem namespace to simulate (absent: `blacksmith`).
    pub provider: Option<IsolatedDeviceBoxProvider>,
    /// The probe's answer (absent: `direct`).
    pub kvm: Option<FakeBoxKvm>,
    /// Absent: `libx264`.
    pub ffmpeg: Option<FakeBoxFfmpeg>,
    /// Absent: 16.
    pub cpus: Option<i64>,
    /// The fake box's MemAvailable, independent of the test host's current load (absent: 64 GiB).
    pub mem_available_bytes: Option<i64>,
    /// The probe's free disk under the device dir (absent: not reported).
    pub disk_free_bytes: Option<i64>,
    /// More probe lines (`nvidia=…`, `x_display=:0`): the box's `probe_lines`, which tests may change.
    pub probe_lines: Vec<String>,
}

/// Its lists are live: what the box records, and what the next probes answer.
#[derive(Clone)]
pub struct FakeLinuxBox {
    /// The device root.
    pub root: String,
    pub connection: Rc<LocalBoxConnection>,
    /// Every exec (command and args), in order.
    pub execs: Rc<RefCell<Vec<Vec<String>>>>,
    /// Every exec's env values (secrets must never appear).
    pub env_values: Rc<RefCell<Vec<String>>>,
    /// Extra lines of the next probes.
    pub probe_lines: Rc<RefCell<Vec<String>>>,
    /// The temporary directory that holds `root`.
    base: String,
}
impl FakeLinuxBox {
    /// Each emulator start's arguments, in order.
    pub async fn emulator_args(&self) -> Vec<String> {
        todo!()
    }
    /// Each emulator start's `DISPLAY=…`, in order.
    pub async fn emulator_displays(&self) -> Vec<String> {
        todo!()
    }
    /// Emulators asked to load a snapshot exit with a failure.
    pub async fn fail_snapshot_loads(&self) -> rt::Result<()> {
        todo!()
    }
    /// `-gpu host` emulators log "Could not start renderer" and never boot.
    pub async fn fail_renderer(&self) -> rt::Result<()> {
        todo!()
    }
    /// Kills what still runs from the root (fake qemu, hub, agent-device daemon) and removes it.
    pub async fn cleanup(&self) -> rt::Result<()> {
        todo!()
    }
}

/// Makes the throwaway root and the connection over it.
pub async fn create_fake_linux_box(options: FakeLinuxBoxOptions) -> rt::Result<FakeLinuxBox> {
    todo!()
}
