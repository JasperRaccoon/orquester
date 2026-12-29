//! Port of apps/daemon/src/devices/toolchain/index.test.ts.
use super::*;
use orq_devices_1::devices::android::avd_config::parse_ini;
use orq_devices_1::devices::android::exec::{ExecOptions, ExecResult};
use rt::path::dirname;
use rt::testing::temp_dir;
use std::cell::{Cell, RefCell};

async fn touch(path: &str, text: &str) -> rt::Result<()> {
    fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE).await?;
    fs::write_file(path, text).await
}

struct Call {
    args: Vec<String>,
    options: ExecOptions,
}
type Log = Rc<RefCell<Vec<Call>>>;

fn after<'a>(args: &'a [String], flag: &str) -> &'a [String] {
    &args[args.iter().position(|arg| arg == flag).unwrap() + 1..]
}

/// A fake Android SDK: unzip, sdkmanager and avdmanager create the files the real ones would.
fn fake_sdk(sdk: &str, log: &Log, fail_install_once: Rc<Cell<bool>>) -> ExecFn {
    let (sdk, log) = (sdk.to_owned(), log.clone());
    Rc::new(move |command, args, options| {
        log.borrow_mut().push(Call { args: args.clone(), options: options.clone() });
        let (sdk, fail) = (sdk.clone(), fail_install_once.clone());
        Box::pin(async move {
            let name = command.rsplit('/').next().unwrap();
            let has = |flag: &str| args.iter().any(|arg| arg == flag);
            match name {
                "unzip" => {
                    let dest = &after(&args, "-d")[0];
                    touch(&join(&[dest, "cmdline-tools", "bin", "sdkmanager"]), "").await?;
                    touch(&join(&[dest, "cmdline-tools", "bin", "avdmanager"]), "").await?;
                    Ok(ExecResult::default())
                }
                "sdkmanager" if has("--licenses") => Ok(ExecResult { stdout: "All SDK package licenses accepted.".into(), ..Default::default() }),
                "sdkmanager" if has("--install") => {
                    if fail.replace(false) {
                        return Ok(ExecResult { exit_code: 1, stderr: "Error: Failed to download emulator: connection reset".into(), ..Default::default() });
                    }
                    for id in after(&args, "--install") {
                        if let Some(on_line) = &options.on_line {
                            on_line(&format!("[=====      ] 50% Downloading {id}"));
                        }
                        match id.as_str() {
                            "platform-tools" => touch(&join(&[&sdk, "platform-tools", "adb"]), "").await?,
                            "emulator" => {
                                touch(&join(&[&sdk, "emulator", "emulator"]), "").await?;
                                touch(&join(&[&sdk, "emulator", "source.properties"]), "Pkg.Revision=37.2.12\n").await?;
                            }
                            _ => touch(&join(&[&sdk, &id.replace(';', "/"), "system.img"]), "").await?,
                        }
                    }
                    Ok(ExecResult::default())
                }
                "avdmanager" => {
                    let path = &after(&args, "--path")[0];
                    let avd_name = &after(&args, "--name")[0];
                    let config = "avd.id=<build>\navd.name=<build>\ndisk.dataPartition.path=<temp>\nhw.lcd.width=1080\nhw.lcd.height=2424\nhw.lcd.density=420\nhw.gpu.mode=auto\n";
                    touch(&join(&[path, "config.ini"]), config).await?;
                    touch(&join(&[&dirname(path), &format!("{avd_name}.ini")]), &format!("path={path}\n")).await?;
                    Ok(ExecResult::default())
                }
                _ => Ok(ExecResult { exit_code: -1, stderr: format!("{name}: not found"), ..Default::default() }),
            }
        })
    })
}

fn fake_download(count: &Rc<Cell<usize>>) -> DownloadFn {
    let count = count.clone();
    Rc::new(move |_, dest, _| {
        count.set(count.get() + 1);
        Box::pin(async move { touch(&dest, "zip").await })
    })
}

fn env(vars: &[(&str, &str)]) -> Env {
    vars.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// A toolchain without npm, over the fakes when given.
fn toolchain(app_dir: &str, env: Env, fakes: Option<(ExecFn, DownloadFn)>) -> Rc<dyn LocalDeviceToolchain> {
    let (exec, download) = fakes.unzip();
    let deps = DeviceToolchainDeps::new(app_dir, env);
    create_device_toolchain(DeviceToolchainDeps { exec, download, node_path: Some("/usr/bin/node".into()), npm_cli: Some(None), ..deps })
}

fn failure_of<T: std::fmt::Debug>(result: rt::Result<T>) -> String {
    result.unwrap_err().message().to_owned()
}

/// android: cmdline-tools, licences, packages; a failed step resumes without redoing the done ones
#[rt::test]
async fn a_failed_android_step_resumes() {
    let app_dir = temp_dir("orq-devices-toolchain-");
    let (log, downloads) = (Log::default(), Rc::new(Cell::new(0)));
    let path = || env(&[("PATH", "/usr/bin")]);
    let probe = toolchain(&app_dir, path(), None);
    let sdk = probe.layout().sdk.clone();
    let chain = toolchain(&app_dir, path(), Some((fake_sdk(&sdk, &log, Rc::new(Cell::new(true))), fake_download(&downloads))));
    let progress: Rc<RefCell<Vec<DeviceHostProgress>>> = Rc::default();
    let on_progress: ProgressFn = Rc::new({
        let progress = progress.clone();
        move |report| progress.borrow_mut().push(report)
    });
    let last_state = || progress.borrow().last().map(|report| report.state);
    let signal = AbortSignal::never();
    let error = chain.ensure_android_sdk(&signal, Some(on_progress.clone())).await.unwrap_err();
    assert_eq!(error.code(), Some("UNAVAILABLE"));
    assert!(rt::re!("Installing the Android SDK failed: .*connection reset").test(error.message()), "{error}");
    assert_eq!(last_state(), Some(DeviceHostProgressState::Failed));
    assert_eq!(downloads.get(), 1);
    let status = chain.android_status(&["pixel-9".to_owned()]).await.unwrap();
    let packages: Vec<(&str, bool)> = status.packages.iter().map(|package| (package.id.as_str(), package.installed)).collect();
    assert_eq!(packages, [("cmdline-tools", true), ("platform-tools", false), ("emulator", false), (ANDROID_SYSTEM_IMAGE, false)]);
    // Resume: the archive is not downloaded again.
    chain.ensure_android_sdk(&signal, Some(on_progress)).await.unwrap();
    assert_eq!(downloads.get(), 1);
    assert_eq!(last_state(), Some(DeviceHostProgressState::Done));
    assert!(progress.borrow().iter().any(|report| report.log_line.as_deref().is_some_and(|line| line.contains("50%"))));
    let accepted = log.borrow().iter().any(|call| call.args.contains(&"--licenses".to_owned()) && call.args.contains(&format!("--sdk_root={sdk}")));
    assert!(accepted);
    // Done: nothing runs again.
    let before = log.borrow().len();
    chain.ensure_android_sdk(&signal, None).await.unwrap();
    assert_eq!(log.borrow().len(), before);
    chain.ensure_system_image(&signal, None).await.unwrap();
    assert_eq!(chain.emulator_revision().await.unwrap().as_deref(), Some("37.2.12"));
    assert!(chain.android_status(&[]).await.unwrap().packages.iter().all(|package| package.installed));
}

/// android: an AVD is created per profile, its config patched; the private env is used
#[rt::test]
async fn an_avd_is_created_per_profile() {
    let app_dir = temp_dir("orq-devices-toolchain-");
    let log = Log::default();
    let sdk = toolchain(&app_dir, Env::new(), None).layout().sdk.clone();
    let fakes = (fake_sdk(&sdk, &log, Rc::default()), fake_download(&Rc::default()));
    let chain = toolchain(&app_dir, env(&[("PATH", "/usr/bin"), ("SECRET", "x")]), Some(fakes));
    let signal = AbortSignal::never();
    let ensure = async |profile: &str, force: bool| chain.ensure_avd(profile, &signal, EnsureAvdOptions { force }).await;
    assert!(failure_of(ensure("pixel-9", false).await).contains("not installed yet"));
    chain.ensure_android_sdk(&signal, None).await.unwrap();
    chain.ensure_system_image(&signal, None).await.unwrap();
    ensure("galaxy-s26", false).await.unwrap();
    let avd = chain.layout().avd.clone();
    let config = parse_ini(&fs::read_file_to_string(&join(&[&avd, "orq-galaxy-s26.avd", "config.ini"])).await.unwrap());
    assert_eq!(config["avd.name"], "orq-galaxy-s26");
    assert_eq!(config["hw.lcd.height"], "1560");
    assert_eq!(config["hw.gpu.mode"], "swangle_indirect");
    assert_eq!(chain.avd_status("galaxy-s26").await.unwrap(), AvdStatus { created: true, ..Default::default() });
    assert_eq!(chain.avd_status("pixel-9").await.unwrap(), AvdStatus::default());
    {
        let log = log.borrow();
        let create = log.iter().find(|call| call.args[0] == "create").unwrap();
        assert_eq!(create.args[..9], ["create", "avd", "--force", "--name", "orq-galaxy-s26", "--package", ANDROID_SYSTEM_IMAGE, "--device", "pixel_9"]);
        let used = create.options.env.as_ref().unwrap();
        assert_eq!(used["ANDROID_AVD_HOME"], avd);
        assert!(!used.contains_key("SECRET"));
    }
    // Current: not made again.
    let before = log.borrow().len();
    ensure("galaxy-s26", false).await.unwrap();
    assert_eq!(log.borrow().len(), before);
    ensure("galaxy-s26", true).await.unwrap();
    assert_eq!(log.borrow().len(), before + 1);
    assert!(failure_of(ensure("iphone-17-pro", false).await).contains("not an Android profile"));
    // The device definition's density is kept (the system image's cutout is in its pixels).
    let marker_path = join(&[&avd, "orq-galaxy-s26.avd", "orq-avd.json"]);
    let mut marker = rt::json::parse(&fs::read_file_to_string(&marker_path).await.unwrap()).unwrap();
    assert_eq!(marker["deviceDensity"], 420);
    // Made for an older config: outdated (made again on the next open), not missing.
    marker["configHash"] = "old".into();
    fs::write_file(&marker_path, rt::json::stringify(&marker)).await.unwrap();
    assert_eq!(chain.avd_status("galaxy-s26").await.unwrap(), AvdStatus { created: false, snapshot: false, outdated: true });
}

/// tools: none installed in a fresh appdir; installing needs npm
#[rt::test]
async fn a_fresh_appdir_has_no_tools() {
    let app_dir = temp_dir("orq-devices-toolchain-");
    let chain = toolchain(&app_dir, Env::new(), None);
    let tools: Vec<_> = chain.tools().await.unwrap().into_iter().map(|tool| (tool.name, tool.installed, tool.path)).collect();
    assert_eq!(tools, [(DeviceToolName::ExpoDeviceHub, false, None), (DeviceToolName::AgentDevice, false, None)]);
    assert_eq!(chain.tool_bin(DeviceToolName::AgentDevice), None);
    assert_eq!(chain.tool_entry(DeviceToolName::ExpoDeviceHub), None);
    assert!(failure_of(chain.ensure_tool(DeviceToolName::AgentDevice, &AbortSignal::never(), None).await).contains("npm was not found"));
}
