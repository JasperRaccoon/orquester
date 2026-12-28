//! Port of apps/daemon/src/devices/hosts/box/android-testing.ts: a fake Linux box for Android box-host tests.
//! `local_box_connection()` (box ops run on this machine) over a throwaway device root holding a scripted SDK and tools that behave
//! like the real ones where the host looks: `emulator` starts a `qemu-system-x86_64` process (a copy of `sleep`) and records its
//! arguments and `DISPLAY` (with `-gpu host` it logs the real emulator's renderer failure when told to, and lives on unbooted as the
//! real one does); `adb` answers `sys.boot_completed`, `emu kill` and the rest; the hub CLI serves `/healthz` and a token-gated
//! `/api/devices` and publishes its 0600 state file; agent-device starts a detached daemon with `daemon.json`. The probe's answer is
//! canned (KVM, ffmpeg and Java need not exist here). For tests only.
pub use super::local_namespace::IsolatedDeviceBoxProvider;
use super::android_remote::{ANDROID_PROBE_SCRIPT, BOX_GOLDEN_MARKER, BOX_GOLDEN_SNAPSHOT, BoxGoldenMarker};
use super::local_namespace::{IsolatedDeviceBoxInput, isolated_device_box};
use orq_api_5::api_pkg::{ANDROID_SYSTEM_IMAGE, device_profile};
use orq_boxes_1::boxes::contracts::BoxExecOptions;
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
use orq_boxes_github_1::boxes::github::device_cache::ANDROID_CACHE_SOURCE;
use orq_devices_1::devices::android::avd_config::avd_hardware;
use orq_devices_1::devices::android::exec::{ExecOptions, exec_file};
use orq_devices_1::devices::toolchain::npm_tools::scrcpy_jar_path;
use orq_devices_2::devices::toolchain::android_sdk::{AvdMarker, profile_hash};
use orq_devices_2::devices::toolchain::{DEVICE_TOOL_VERSIONS, DeviceToolName};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::os::tmpdir;
use rt::path::{basename, dirname, join};
use rt::process::{SpawnSyncOptions, exec_file_sync, node_path, node_version};
use rt::{Error, json};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const FAKE_EMULATOR: &str = r#"#!/bin/sh
# Fake emulator: record the arguments and DISPLAY, refuse a snapshot boot when told to, become "qemu".
root=$(cd "$(dirname "$0")/../.." && pwd)
printf '%s\n' "$*" >> "$root/emulator-args.log"
printf 'DISPLAY=%s\n' "${DISPLAY:-}" >> "$root/emulator-env.log"
port=
prev=
for arg in "$@"; do
  if [ "$prev" = -port ]; then port=$arg; fi
  prev=$arg
done
case " $* " in
  *" -snapshot "*) if [ -f "$root/fail-snapshot" ]; then echo "snapshot load failed" >&2; exit 1; fi ;;
esac
echo $$ > "$root/emu-$port.pid"
rm -f "$root/emu-$port.stuck"
case " $* " in
  *" -gpu host "*) if [ -f "$root/fail-renderer" ]; then echo "ERROR        | Could not start renderer"; touch "$root/emu-$port.stuck"; fi ;;
esac
exec "$root/android-sdk/emulator/qemu/qemu-system-x86_64" 600
"#;

const FAKE_ADB: &str = r#"#!/bin/sh
root=$(cd "$(dirname "$0")/../.." && pwd)
case "$1" in
  start-server|kill-server|devices) exit 0 ;;
esac
serial=$2
shift 2
case "$1" in
  shell)
    case "$*" in
      *sys.boot_completed*) [ -f "$root/emu-${serial#emulator-}.stuck" ] || echo 1 ;;
    esac
    exit 0 ;;
  emu)
    port=${serial#emulator-}
    if [ "$2" = kill ] && [ -f "$root/emu-$port.pid" ]; then kill "$(cat "$root/emu-$port.pid")" 2> /dev/null; rm -f "$root/emu-$port.pid"; fi
    echo OK
    exit 0 ;;
esac
exit 0
"#;

const FAKE_HUB: &str = r#"import { createServer } from "node:http";
import { randomBytes } from "node:crypto";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
const args = process.argv.slice(2);
const port = Number(args[args.indexOf("--port") + 1]);
const token = randomBytes(16).toString("hex");
const server = createServer((req, res) => {
  if (req.url === "/healthz") return res.end("ok");
  if (req.headers.authorization !== "Bearer " + token) { res.statusCode = 401; return res.end(); }
  res.setHeader("content-type", "application/json");
  res.end(JSON.stringify({ devices: [] }));
});
server.listen(port, "127.0.0.1", () => {
  writeFileSync(join(process.env.EXPO_DEVICE_HUB_STATE_DIR, "server-" + port + ".json"), JSON.stringify({ pid: process.pid, port, token }), { mode: 0o600 });
  console.log("hub ready at http://127.0.0.1:" + port + "/?token=" + token);
});
process.on("SIGTERM", () => process.exit(0));
"#;

const FAKE_AGENT_DEVICE: &str = r#"#!/usr/bin/env node
import { createServer } from "node:http";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { existsSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
const state = process.env.AGENT_DEVICE_STATE_DIR;
const file = join(state, "daemon.json");
const command = process.argv[2];
if (command === "__serve") {
  const token = randomBytes(16).toString("hex");
  const server = createServer((req, res) => res.end(req.url === "/health" ? "ok" : "{}"));
  server.listen(0, "127.0.0.1", () => {
    writeFileSync(file, JSON.stringify({ pid: process.pid, httpPort: server.address().port, token }), { mode: 0o600 });
    process.send("ready", () => process.disconnect());
  });
} else if (command === "devices") {
  if (!existsSync(file)) {
    await new Promise((resolve, reject) => {
      const daemon = spawn(process.execPath, [fileURLToPath(import.meta.url), "__serve"], { detached: true, stdio: ["ignore", "ignore", "ignore", "ipc"], env: process.env });
      const exited = (code, signal) => reject(new Error("fake agent-device exited before readiness: " + (signal ?? code)));
      daemon.once("error", reject);
      daemon.once("exit", exited);
      daemon.once("message", () => {
        daemon.off("error", reject);
        daemon.off("exit", exited);
        resolve();
      });
      daemon.unref();
    });
  }
  console.log("[]");
} else if (command === "daemon" && process.argv[3] === "stop") {
  try { process.kill(JSON.parse(readFileSync(file, "utf8")).pid, "SIGTERM"); } catch {}
  rmSync(file, { force: true });
}
"#;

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
        log_lines(&join(&[&self.root, "emulator-args.log"])).await
    }
    /// Each emulator start's `DISPLAY=…`, in order.
    pub async fn emulator_displays(&self) -> Vec<String> {
        log_lines(&join(&[&self.root, "emulator-env.log"])).await
    }
    /// Emulators asked to load a snapshot exit with a failure.
    pub async fn fail_snapshot_loads(&self) -> rt::Result<()> {
        fs::write_file(&join(&[&self.root, "fail-snapshot"]), "").await
    }
    /// `-gpu host` emulators log "Could not start renderer" and never boot.
    pub async fn fail_renderer(&self) -> rt::Result<()> {
        fs::write_file(&join(&[&self.root, "fail-renderer"]), "").await
    }
    /// Kills what still runs from the root (fake qemu, hub, agent-device daemon) and removes it.
    pub async fn cleanup(&self) -> rt::Result<()> {
        // Anything still running from this root (fake qemu, hub, agent-device daemon) goes.
        let _ = exec_file("pkill", &["-f".to_owned(), self.root.clone()], ExecOptions::default()).await;
        fs::rm(&self.base, RmOptions::RECURSIVE_FORCE).await
    }
}

async fn write(path: &str, text: &str) -> rt::Result<()> {
    fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE).await?;
    fs::write_file(path, text).await
}

/// Another process writes the executable: a child forked by a parallel test would briefly hold our own write descriptor (ETXTBSY).
async fn write_executable(path: &str, text: &str) -> rt::Result<()> {
    fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE).await?;
    let options = SpawnSyncOptions { input: Some(text.as_bytes().to_vec()), ..Default::default() };
    exec_file_sync("/bin/sh", &["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh", path], options)?;
    Ok(())
}

async fn log_lines(path: &str) -> Vec<String> {
    let text = fs::read_file_to_string(path).await.unwrap_or_default();
    text.split('\n').filter(|line| !line.is_empty()).map(str::to_owned).collect()
}

/// Makes the throwaway root and the connection over it.
pub async fn create_fake_linux_box(options: FakeLinuxBoxOptions) -> rt::Result<FakeLinuxBox> {
    let base = fs::mkdtemp(&join(&[&tmpdir(), "orq-linux-box-"])).await?;
    let root = join(&[&base, "devices"]);
    let sdk = join(&[&root, "android-sdk"]);
    write_executable(&join(&[&sdk, "emulator", "emulator"]), FAKE_EMULATOR).await?;
    write(&join(&[&sdk, "emulator", "source.properties"]), "Pkg.Revision=37.2.12\n").await?;
    fs::mkdir(&join(&[&sdk, "emulator", "qemu"]), MkdirOptions::RECURSIVE).await?;
    // Copied by another process, for the reason `write_executable` gives.
    exec_file_sync("cp", &["/bin/sleep", &join(&[&sdk, "emulator", "qemu", "qemu-system-x86_64"])], SpawnSyncOptions::default())?;
    write_executable(&join(&[&sdk, "platform-tools", "adb"]), FAKE_ADB).await?;
    write_executable(&join(&[&sdk, "cmdline-tools", "latest", "bin", "sdkmanager"]), "#!/bin/sh\nexit 0\n").await?;
    write_executable(&join(&[&sdk, "cmdline-tools", "latest", "bin", "avdmanager"]), "#!/bin/sh\nexit 0\n").await?;
    write(&join(&[&sdk, &ANDROID_SYSTEM_IMAGE.replace(';', "/"), "system.img"]), "").await?;
    let Some(profile) = device_profile("pixel-9") else { return Err(Error::new("no pixel-9 profile")) };
    let id = &profile.id;
    let avd = join(&[&root, "avd", &format!("orq-{id}.avd")]);
    write(&join(&[&root, "avd", &format!("orq-{id}.ini")]), &format!("path={avd}\n")).await?;
    write(&join(&[&avd, "snapshots", BOX_GOLDEN_SNAPSHOT, "snapshot.pb"]), "").await?;
    if options.cache_avds == Some(FakeCacheAvds::Legacy) {
        let config = format!("avd.name=orq-{id}\nhw.lcd.width=1080\nhw.lcd.height=2424\nhw.lcd.density=420\n");
        write(&join(&[&avd, "config.ini"]), &config).await?;
    } else {
        // What the cache script writes (`boxes/github/device_cache.rs`): the tuned config and both markers.
        let hardware = avd_hardware(profile);
        let config_hash = profile_hash(profile);
        let config =
            format!("avd.name=orq-{id}\nhw.lcd.width={}\nhw.lcd.height={}\nhw.lcd.density={}\n", hardware.width, hardware.height, hardware.density);
        write(&join(&[&avd, "config.ini"]), &config).await?;
        let created_at = "2026-10-27T00:00:00.000Z".to_owned();
        let source = Some(ANDROID_CACHE_SOURCE.to_owned());
        let marker = AvdMarker { profile: id.clone(), config_hash: config_hash.clone(), created_at: created_at.clone(), device_density: Some(420.0), source: source.clone() };
        write(&join(&[&avd, "orq-avd.json"]), &json::stringify(&marker)).await?;
        let marker = BoxGoldenMarker {
            snapshot: BOX_GOLDEN_SNAPSHOT.to_owned(),
            gpu: options.cache_gpu.unwrap_or_else(|| "swiftshader_indirect".to_owned()),
            config_hash,
            emulator_revision: Some("37.2.12".to_owned()),
            created_at,
            source,
            abi: None,
        };
        write(&join(&[&avd, BOX_GOLDEN_MARKER]), &json::stringify(&marker)).await?;
    }
    let tools = join(&[&root, "tools", "node_modules"]);
    let package = |name: DeviceToolName| json::stringify(&json!({ "name": name.as_str(), "version": DEVICE_TOOL_VERSIONS[&name] }));
    write(&join(&[&tools, "expo-device-hub", "package.json"]), &package(DeviceToolName::ExpoDeviceHub)).await?;
    write(&join(&[&tools, "expo-device-hub", "dist", "server", "cli.mjs"]), FAKE_HUB).await?;
    write(&join(&[&tools, "agent-device", "package.json"]), &package(DeviceToolName::AgentDevice)).await?;
    write_executable(&join(&[&tools, "agent-device", "bin", "agent-device.mjs"]), FAKE_AGENT_DEVICE).await?;
    write(&scrcpy_jar_path(&join(&[&root, "tools"])), "jar").await?;
    let node = node_path();
    let mut probe = vec![
        format!("path={}:/usr/bin:/bin", dirname(&node)),
        "os=Linux".to_owned(),
        "user=orquester".to_owned(),
        format!("node={node}"),
        format!("node_version={}", node_version()),
        "npm=".to_owned(),
        format!("kvm={}", options.kvm.unwrap_or(FakeBoxKvm::Direct)),
        format!("ffmpeg={}", options.ffmpeg.unwrap_or(FakeBoxFfmpeg::Libx264)),
        "java=1".to_owned(),
        "java_home=".to_owned(),
        "unzip=1".to_owned(),
        "sudo=0".to_owned(),
        format!("cpus={}", options.cpus.unwrap_or(16)),
    ];
    probe.extend(options.disk_free_bytes.map(|bytes| format!("disk_free_kb={}", bytes.div_euclid(1024))));
    let probe_lines = Rc::new(RefCell::new(options.probe_lines));
    let execs: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let env_values: Rc<RefCell<Vec<String>>> = Rc::default();
    let provider = options.provider.unwrap_or(IsolatedDeviceBoxProvider::Blacksmith);
    let connection = isolated_device_box(IsolatedDeviceBoxInput { root: root.clone(), box_id: "linux-box".to_owned(), provider })?;
    let memory = format!("MemAvailable: {} kB", options.mem_available_bytes.unwrap_or(64 * 1024 * 1024 * 1024).div_euclid(1024));
    let exec = connection.exec.borrow().clone();
    let (calls, values, extra) = (execs.clone(), env_values.clone(), probe_lines.clone());
    connection.exec.replace(Rc::new(move |spec| {
        calls.borrow_mut().push(std::iter::once(&spec.command).chain(&spec.args).cloned().collect());
        values.borrow_mut().extend(spec.env.iter().flat_map(|env| env.values().cloned()));
        let print = |name: &str, text: String| {
            let args = ["-c".to_owned(), r#"printf "%s\n" "$1""#.to_owned(), name.to_owned(), text];
            exec(BoxExecOptions { command: "/bin/sh".to_owned(), args: args.into(), ..Default::default() })
        };
        if spec.command == "/bin/sh" && spec.args.get(1).is_some_and(|script| script == ANDROID_PROBE_SCRIPT) {
            let lines: Vec<String> = probe.iter().chain(extra.borrow().iter()).cloned().collect();
            return print("probe", lines.join("\n"));
        }
        if basename(&spec.command) == "cat" && spec.args == ["/proc/meminfo"] {
            return print("memory", memory.clone());
        }
        exec(spec)
    }));
    Ok(FakeLinuxBox { root, connection, execs, env_values, probe_lines, base })
}
