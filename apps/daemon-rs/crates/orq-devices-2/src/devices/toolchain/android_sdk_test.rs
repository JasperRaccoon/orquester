//! Port of apps/daemon/src/devices/toolchain/android-sdk.test.ts.
use super::*;
use rt::testing::temp_dir;
use std::cell::RefCell;

/// Install cmdline-tools for `platform` with a fake download and unzip; resolves what was downloaded, and the SDK's dir.
async fn install(root: &str, platform: Option<SdkHostPlatform>) -> (Vec<PinnedDownload>, String) {
    let sdk = join(&[root, "sdk"]);
    let fetched = Rc::new(RefCell::new(Vec::new()));
    let download: DownloadFn = Rc::new({
        let fetched = fetched.clone();
        move |file, dest, _| {
            fetched.borrow_mut().push(file);
            Box::pin(async move {
                fs::mkdir(&join(&[&dest, ".."]), fs::MkdirOptions::RECURSIVE).await?;
                fs::write_file(&dest, "zip").await
            })
        }
    });
    // `unzip -q -o <zip> -d <staging>` lays out the archive's `cmdline-tools/bin`.
    let exec: ExecFn = Rc::new(|command, args, _| {
        Box::pin(async move {
            assert_eq!(command, "unzip");
            let staging = &args[args.iter().position(|arg| arg == "-d").unwrap() + 1];
            fs::mkdir(&join(&[staging, "cmdline-tools", "bin"]), fs::MkdirOptions::RECURSIVE).await?;
            for tool in ["sdkmanager", "avdmanager"] {
                fs::write_file(&join(&[staging, "cmdline-tools", "bin", tool]), "").await?;
            }
            Ok(ExecResult::default())
        })
    });
    let paths = SdkPaths { sdk: sdk.clone(), avd: join(&[root, "avd"]) };
    let deps = SdkDeps { exec, download, env: Env::new(), downloads: join(&[root, "downloads"]), executor: None, platform };
    install_cmdline_tools(&paths, &deps, &AbortSignal::never(), Rc::new(|_, _| {})).await.unwrap();
    (fetched.take(), sdk)
}

/// the Android command-line tools: an Apple Silicon Mac gets Google's mac_arm64 archive of the same build; Linux keeps its own
#[rt::test]
async fn each_platform_gets_its_own_archive() {
    let root = temp_dir("orq-sdk-");
    let (fetched, sdk) = install(&root.join("mac"), Some(SdkHostPlatform::DarwinArm64)).await;
    assert_eq!(fetched, [CMDLINE_TOOLS_MAC_ARM64.download]);
    assert!(fs::sync::exists(&sdkmanager_path(&sdk)));
    let (fetched, _) = install(&root.join("linux"), None).await;
    assert_eq!(fetched, [CMDLINE_TOOLS.download]);
    assert_eq!(CMDLINE_TOOLS_MAC_ARM64.revision, CMDLINE_TOOLS.revision);
}
