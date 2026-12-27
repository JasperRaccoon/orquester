//! Port of apps/daemon/src/devices/hosts/box/simslim.test.ts.
use super::*;
use orq_boxes_github_1::boxes::github::device_cache::{SIMSLIM_INSTALL_SCRIPT, SIMSLIM_RELEASE};
use rt::fs::{MkdirOptions, RmOptions, sync};
use rt::path::join;
use rt::process::{SpawnSyncOptions, SpawnSyncReturns, spawn_sync};
use rt::testing::temp_dir;
use serde_json::json;

const UDID: &str = "6F1C2E9A-3B7D-4E21-9C55-0A8B1D2E3F40";

fn fixture(name: &str) -> String {
    rt::testing::fixture(&format!("devices/fixtures/simslim/{name}"))
}

/// builds the commands the host runs in the default device set
#[test]
fn builds_the_commands_the_host_runs_in_the_default_device_set() {
    let profile_path = simslim_profile_path("/var/lib/orquester/devices");
    assert_eq!(profile_path, "/var/lib/orquester/devices/simslim-profile.json");
    assert_eq!(simslim_bin("/var/lib/orquester/devices/tools"), "/var/lib/orquester/devices/tools/simslim/v0.13.0/simslim");
    let on = SimslimOnInput { udid: "U1", profile_path: &profile_path, ..Default::default() };
    assert_eq!(simslim_on_args(&on), ["on", "U1", "--profile", &profile_path]);
    let preserving = SimslimOnInput { preserve_boot_state: true, ..on };
    assert_eq!(simslim_on_args(&preserving), ["on", "U1", "--profile", &profile_path, "--preserve-boot-state"]);
    let running = SimslimOnInput { no_reboot: true, ..on };
    assert_eq!(simslim_on_args(&running), ["on", "U1", "--profile", &profile_path, "--no-reboot"]);
    assert_eq!(simslim_verify_args("U1", &profile_path), ["verify", "U1", "--profile", &profile_path, "--json"]);
    assert_eq!(simslim_top_args(), ["top", "--json"]);
    assert_eq!(simslim_measure_args("U1"), ["measure", "U1", "--json"]);
}

/// writes a profile simslim accepts: known fields only, managed labels kept
#[test]
fn writes_a_profile_simslim_accepts_known_fields_only_managed_labels_kept() {
    let parsed = json::parse(ORQ_SLIM_PROFILE_JSON).unwrap();
    // `SlimProfile` decodes with DisallowUnknownFields.
    let mut keys: Vec<&String> = parsed.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["description", "except", "keep", "name"]);
    assert_eq!(parsed["keep"], json!(["com.apple.apsd", "com.apple.swcd", "com.apple.assetsd"]));
    assert_eq!(parsed["except"], json!([]));
}

/// gates on iOS 18.5, the first runtime whose overrides persist
#[test]
fn gates_on_ios_18_5_the_first_runtime_whose_overrides_persist() {
    for version in ["18.5", "18.6", "26.2", "27.0", "19"] {
        assert!(slimmable_ios(version), "{version}");
    }
    for version in ["18.4.1", "18.3", "17.5", "", "abc"] {
        assert!(!slimmable_ios(version), "{version}");
    }
}

/// parses `top --json` (TopOutput)
#[test]
fn parses_top_json_top_output() {
    let top = parse_simslim_top(&fixture("top.json")).unwrap();
    assert_eq!(top.total_bytes, 5_261_334_937.0);
    assert_eq!(top.sims.len(), 3);
    let first = SimslimTopSim {
        udid: UDID.to_owned(),
        name: "orq-L1".to_owned(),
        state: "Booted".to_owned(),
        os_version: "27.0".to_owned(),
        managed_disabled: Some(173.0),
        managed_total: 176.0,
        memory: Some(SimslimMeasurement { processes: 71.0, bytes: 966_367_641.0, cpu: 3.4 }),
    };
    assert_eq!(top.sims[0], first);
    assert!(is_slim(&top.sims[0]));
    assert!(!is_slim(&top.sims[1]), "the owner's stock simulator");
    assert_eq!((top.sims[2].managed_disabled, top.sims[2].memory), (None, None), "unreadable status and memory");
    assert_eq!(parse_simslim_top(&fixture("top-empty.json")), Some(SimslimTop::default()));
    // Captured on a Blacksmith Mac: three slim simulators, 0.59–0.68 GiB each.
    let captured = parse_simslim_top(&fixture("top-captured.json")).unwrap();
    assert_eq!(captured.sims.len(), 3);
    assert!(captured.sims.iter().all(|sim| is_slim(sim) && sim.memory.is_some_and(|memory| memory.bytes < 0.75 * 1024f64.powi(3))));
    assert_eq!(parse_simslim_top("not json"), None);
    assert_eq!(parse_simslim_top(r#"{"sims":"x"}"#), None);
    // A missing total is summed.
    let untotalled = json!({ "sims": [{ "udid": "A", "memory": { "bytes": 5 } }, { "udid": "B", "memory": { "bytes": 7 } }] });
    assert_eq!(parse_simslim_top(&json::stringify(&untotalled)).unwrap().total_bytes, 12.0);
}

/// parses `verify --json` (VerifyResult)
#[test]
fn parses_verify_json_verify_result() {
    let ok = SimslimVerify { udid: UDID.to_owned(), ok: true, ..Default::default() };
    assert_eq!(parse_simslim_verify(&fixture("verify-ok.json")), Some(ok));
    let drift = SimslimVerify {
        udid: UDID.to_owned(),
        ok: false,
        missing: vec!["com.apple.Spotlight".to_owned(), "com.apple.photoanalysisd".to_owned()],
        extra: vec!["com.apple.apsd".to_owned()],
    };
    assert_eq!(parse_simslim_verify(&fixture("verify-drift.json")), Some(drift));
    assert_eq!(parse_simslim_verify("simulator must be booted to read its state"), None);
}

/// reads the install script's answer
#[test]
fn reads_the_install_scripts_answer() {
    let installed = SimslimInstall::Installed { version: "0.13.0".to_owned() };
    assert_eq!(parse_simslim_install("simslim 0.13.0\n"), Some(installed));
    let unsupported = SimslimInstall::Unsupported { reason: "Darwin x86_64".to_owned() };
    assert_eq!(parse_simslim_install("downloading\nsimslim-unsupported Darwin x86_64\n"), Some(unsupported));
    assert_eq!(parse_simslim_install(""), None);
    assert!(is_pinned_simslim(parse_simslim_install("simslim 0.13.0").as_ref()));
    assert!(!is_pinned_simslim(parse_simslim_install("simslim 0.12.2").as_ref()));
}

struct ScriptRun {
    result: SpawnSyncReturns,
    again: Option<SpawnSyncReturns>,
    calls: usize,
    calls_after: usize,
}

/// Run the script with stub `uname`, `curl` and `shasum` first on PATH.
fn run_script(os: &str, arch: &str, sum: &str, repeat: bool) -> ScriptRun {
    let dir = temp_dir("orq-simslim-");
    let (bin, tools, pkg) = (dir.join("bin"), dir.join("tools"), dir.join("pkg"));
    for path in [&bin, &tools, &pkg] {
        sync::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
    }
    let executable = |file: &str, body: &str| {
        sync::write_file(file, format!("#!/bin/sh\n{body}\n")).unwrap();
        sync::chmod(file, 0o755).unwrap();
    };
    // The "release": a tarball whose simslim prints the pinned version.
    executable(&join(&[&pkg, "simslim"]), &format!("echo 'simslim {}'", SIMSLIM_RELEASE.version));
    let (release, log) = (dir.join("release.tar.gz"), dir.join("calls"));
    spawn_sync("tar", &["-czf", &release, "-C", &pkg, "simslim"], SpawnSyncOptions::default()).unwrap();
    executable(&join(&[&bin, "uname"]), &format!(r#"[ "$1" = -m ] && echo {arch} || echo {os}"#));
    let curl = format!(r#"while [ $# -gt 0 ]; do [ "$1" = -o ] && out=$2; shift; done; cp "{release}" "$out"; echo curl >> "{log}""#);
    executable(&join(&[&bin, "curl"]), &curl);
    executable(&join(&[&bin, "shasum"]), &format!(r#"echo "{sum}  $3""#));
    let install = || {
        let env = [("PATH", format!("{bin}:/usr/bin:/bin")), ("TOOLS", tools.clone()), ("TMPDIR", dir.path().to_owned())];
        let env = env.into_iter().map(|(key, value)| (key.to_owned(), value)).collect();
        spawn_sync("/bin/sh", &["-c", &SIMSLIM_INSTALL_SCRIPT, "simslim-install"], SpawnSyncOptions { env: Some(env), ..Default::default() }).unwrap()
    };
    let downloads = || sync::read_file_to_string(&log).map_or(0, |calls| calls.lines().filter(|line| !line.is_empty()).count());
    let result = install();
    let calls = downloads();
    let again = repeat.then(install);
    let calls_after = downloads();
    sync::rm(dir.path(), RmOptions::RECURSIVE_FORCE).unwrap();
    ScriptRun { result, again, calls, calls_after }
}

/// downloads the pinned release once, checks its SHA-256, and reports the version
#[test]
fn downloads_the_pinned_release_once_checks_its_sha_256_and_reports_the_version() {
    let ScriptRun { result, again, calls, calls_after } = run_script("Darwin", "arm64", &SIMSLIM_RELEASE.sha256, true);
    assert_eq!(result.status, Some(0), "{}", result.stderr_text());
    let installed = SimslimInstall::Installed { version: SIMSLIM_RELEASE.version.to_string() };
    assert_eq!(parse_simslim_install(&result.stdout_text()), Some(installed));
    assert_eq!(calls, 1);
    assert_eq!(again.unwrap().status, Some(0));
    assert_eq!(calls_after, 1, "an installed pinned binary is not downloaded again");
}

/// refuses a release whose checksum differs, and skips Macs it cannot run on
#[test]
fn refuses_a_release_whose_checksum_differs_and_skips_macs_it_cannot_run_on() {
    let bad = run_script("Darwin", "arm64", &"0".repeat(64), false).result;
    assert_ne!(bad.status, Some(0));
    assert!(bad.stderr_text().contains("checksum mismatch"));
    for (os, arch) in [("Darwin", "x86_64"), ("Linux", "arm64")] {
        let skipped = run_script(os, arch, &SIMSLIM_RELEASE.sha256, false).result;
        assert_eq!(skipped.status, Some(0));
        let unsupported = SimslimInstall::Unsupported { reason: format!("{os} {arch}") };
        assert_eq!(parse_simslim_install(&skipped.stdout_text()), Some(unsupported));
    }
}
