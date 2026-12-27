use super::*;
use rt::fs;
use rt::process::{SpawnSyncOptions, SpawnSyncReturns, spawn_sync};
use rt::testing::TempDir;
use serde_json::{Value, json};

/// `dir/bin/<name>`, an executable script.
fn fake_tool(dir: &TempDir, name: &str, script: &str) {
    let bin = dir.join("bin");
    fs::sync::mkdir(&bin, Default::default()).unwrap();
    let file = dir.join(&format!("bin/{name}"));
    fs::sync::write_file(&file, script).unwrap();
    fs::sync::chmod(&file, 0o755).unwrap();
}
/// The step script under bash, with `dir/bin` first on the PATH.
fn run_step(dir: &TempDir, script: &str, extra: &[(&str, &str)]) -> SpawnSyncReturns {
    let mut env = rt::env::all();
    env.insert("PATH".into(), format!("{}:{}", dir.join("bin"), rt::env::get("PATH").unwrap_or_default()));
    env.extend(extra.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())));
    spawn_sync("bash", &["-c", script], SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap()
}

/// device tool installation uses the lockfile without dependency lifecycle scripts
#[test]
fn device_tools_install_from_the_lockfile_without_scripts() {
    assert!(rt::re!(r"npm ci[^\n]*--ignore-scripts").test(&DEVICE_TOOLS_STEP_SCRIPT));
}

/// the Android cache installs the x86_64 API 35 image and SDK tools
#[test]
fn the_android_cache_installs_the_image_and_the_sdk_tools() {
    for pkg in ["platform-tools", "emulator", "system-images;android-35;google_apis;x86_64"] {
        assert!(ANDROID_SDK_STEP_SCRIPT.contains(&format!("'{pkg}'")), "{pkg}");
    }
}

/// the KVM step installs the udev rule that opens /dev/kvm to every user
#[rt::test]
async fn the_kvm_step_installs_the_udev_rule() {
    let dir = rt::testing::temp_dir("orq-kvm-step-");
    let rule = dir.join("rule");
    fake_tool(&dir, "sudo", "#!/bin/sh\nif [ \"$1\" = tee ]; then cat > \"$RULE\"; elif [ \"$1\" != udevadm ]; then exit 1; fi\n");
    let result = run_step(&dir, KVM_STEP_SCRIPT, &[("RULE", &rule)]);
    assert_eq!(result.status, Some(0), "{}", result.stderr_text());
    let rule = fs::sync::read_file_to_string(&rule).unwrap();
    assert_eq!(rule.trim(), r#"KERNEL=="kvm", GROUP="kvm", MODE="0666", OPTIONS+="static_node=kvm""#);
}

/// the iOS runner build picks the newest available iOS runtime and its newest iPhone
#[rt::test]
async fn the_ios_runner_build_picks_the_newest_runtime_and_iphone() {
    let dir = rt::testing::temp_dir("orq-apple-step-");
    let created = dir.join("created");
    let data = dir.join("runtimes.json");
    // Stop at the native creation boundary; no simulator or agent-device is started on this host.
    fake_tool(
        &dir,
        "xcrun",
        "#!/bin/sh\nif [ \"$*\" = \"simctl list -j runtimes\" ]; then cat \"$RUNTIMES\"; elif [ \"$1 $2\" = \"simctl create\" ]; then printf \"%s\\n\" \"$@\" > \"$CREATED\"; exit 1; else exit 7; fi\n",
    );
    let phone = |id: &str| json!({ "identifier": format!("com.apple.CoreSimulator.SimDeviceType.{id}"), "productFamily": "iPhone" });
    let runtime = |version: &str, available: bool| {
        json!({
            "identifier": format!("com.apple.CoreSimulator.SimRuntime.iOS-{}", version.replace('.', "-")),
            "version": version,
            "platform": "iOS",
            "isAvailable": available,
            "supportedDeviceTypes": [phone("iPhone-16"), phone("iPhone-17-Pro"), { "identifier": "iPad-Pro", "productFamily": "iPad" }],
        })
    };
    let write = |runtimes: Value| fs::sync::write_file(&data, json!({ "runtimes": runtimes }).to_string()).unwrap();
    write(json!([
        runtime("26.4.1", true),
        runtime("27.0", true),
        runtime("26.10", true),
        runtime("28.0", false),
        { "platform": "watchOS", "version": "30.0", "isAvailable": true },
    ]));
    let run = || run_step(&dir, &APPLE_RUNNER_STEP_SCRIPT, &[("RUNTIMES", &data), ("CREATED", &created)]);
    let stopped = run();
    assert_eq!(stopped.status, Some(1), "the fixture stops after recording the selected simulator: {}", stopped.stderr_text());
    let recorded = fs::sync::read_file_to_string(&created).unwrap();
    let recorded: Vec<&str> = recorded.trim().split('\n').collect();
    assert_eq!(
        recorded[recorded.len() - 2..],
        ["com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro", "com.apple.CoreSimulator.SimRuntime.iOS-27-0"]
    );
    fs::sync::rm(&created, Default::default()).unwrap();
    write(json!([]));
    assert_ne!(run().status, Some(0));
    assert_eq!(fs::sync::read_file(&created).unwrap_err().code(), Some("ENOENT"));
}
