//! Port of apps/daemon/src/devices/toolchain/npm-tools.test.ts (`npm_tools.rs` and `download.rs` are in orq-devices-1; the pins are
//! this module's [`DEVICE_TOOL_VERSIONS`]).
use super::*;
use orq_devices_1::devices::android::exec::ExecResult;
use orq_devices_1::devices::toolchain::download::{DownloadOptions, PinnedDownload, download_pinned};
use orq_devices_1::devices::toolchain::npm_tools::{BOX_TOOLS_LOCK, INSTALL_SENTINEL, prune_tool_versions, tool_lock};
use rt::fetch::{Response, fetch_fn, override_fetch};
use rt::json::{self, Value};
use rt::path::dirname;
use rt::testing::temp_dir;
use std::cell::{Cell, RefCell};

fn agent_device() -> &'static str {
    &DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice]
}

type Calls = Rc<RefCell<Vec<Vec<String>>>>;

/// `npm ci` that "installs" the lock's package entry module into the prefix; `fail` makes it exit 1.
fn fake_npm(calls: &Calls, fail: bool) -> ExecFn {
    let calls = calls.clone();
    Rc::new(move |_, args, _| {
        calls.borrow_mut().push(args.clone());
        Box::pin(async move {
            if fail {
                return Ok(ExecResult { exit_code: 1, stderr: "npm error code E404\nnpm error 404 Not Found".into(), ..Default::default() });
            }
            let prefix = &args[args.iter().position(|arg| arg == "--prefix").unwrap() + 1];
            let pkg = json::parse(&fs::read_file_to_string(&join(&[prefix, "package.json"])).await?)?;
            assert!(fs::sync::exists(&join(&[prefix, "package-lock.json"])), "the lockfile is in the prefix");
            let name = pkg["dependencies"].as_object().unwrap().keys().next().unwrap();
            let entry = join(&[prefix, ToolEntry::of(name).unwrap().entry]);
            fs::mkdir(&dirname(&entry), MkdirOptions::RECURSIVE).await?;
            fs::write_file(&entry, "// entry\n").await?;
            Ok(ExecResult { stdout: "added 1 package".into(), ..Default::default() })
        })
    })
}
fn deps(exec: ExecFn, downloads: &str) -> NpmInstallDeps {
    let download: DownloadFn = Rc::new(|_, _, _| Box::pin(async { Err(Error::new("unexpected download while installing agent-device")) }));
    NpmInstallDeps { exec, download, node_path: "/n".into(), npm_cli: "/c".into(), env: Env::new(), downloads: downloads.into() }
}
async fn install(root: &str, version: &str, exec: ExecFn) -> rt::Result<String> {
    install_npm_tool(root, "agent-device", version, &deps(exec, root), &AbortSignal::never(), None).await
}

/// pinned downloads verify actual bytes, reuse verified cache and preserve prior files on checksum failure
#[rt::test]
async fn pinned_downloads_verify_the_bytes() {
    let root = temp_dir("orq-devices-npm-");
    let (calls, body) = (Rc::new(Cell::new(0)), Rc::new(Cell::new("hello")));
    let _fetch = override_fetch(fetch_fn({
        let (calls, body) = (calls.clone(), body.clone());
        move |_, _| {
            calls.set(calls.get() + 1);
            let body = body.get();
            async move { Response::new(body, ()) }
        }
    }));
    let file = PinnedDownload { url: "https://fixture.invalid/tool".into(), sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(), size: None };
    let dest = root.join("tool");
    download_pinned(&file, &dest, DownloadOptions::default()).await.unwrap();
    assert_eq!(fs::read_file_to_string(&dest).await.unwrap(), "hello");
    download_pinned(&file, &dest, DownloadOptions::default()).await.unwrap();
    assert_eq!(calls.get(), 1);
    body.set("untrusted bytes");
    let wrong = PinnedDownload { sha256: "0".repeat(64).into(), ..file };
    assert!(download_pinned(&wrong, &dest, DownloadOptions::default()).await.unwrap_err().message().contains("checksum"));
    assert_eq!(calls.get(), 2);
    assert_eq!(fs::read_file_to_string(&dest).await.unwrap(), "hello");
    assert!(!fs::sync::exists(&format!("{dest}.part")));
}

/// install: a failed npm leaves nothing installed and no staging dir; the error names npm's last line
#[rt::test]
async fn a_failed_npm_leaves_nothing_installed() {
    let root = temp_dir("orq-devices-npm-");
    let version = agent_device();
    let failed = install(&root, version, fake_npm(&Calls::default(), true)).await;
    assert!(failed.unwrap_err().message().contains("404 Not Found"));
    assert!(!is_tool_installed(&root, "agent-device", version));
    let left: Vec<String> = fs::readdir(&root).await.unwrap().into_iter().filter(|entry| !entry.starts_with(".agent-device.lock")).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// install: a dir without the sentinel is not installed and is replaced
#[rt::test]
async fn a_dir_without_the_sentinel_is_replaced() {
    let root = temp_dir("orq-devices-npm-");
    let version = agent_device();
    root.write(&format!("agent-device@{version}/node_modules/agent-device/bin/agent-device.mjs"), "");
    assert!(!is_tool_installed(&root, "agent-device", version));
    let calls = Calls::default();
    install(&root, version, fake_npm(&calls, false)).await.unwrap();
    assert_eq!(calls.borrow().len(), 1);
    assert!(is_tool_installed(&root, "agent-device", version));
    assert_eq!(calls.borrow()[0][..3], ["/c", "ci", "--ignore-scripts"]);
    install(&root, version, fake_npm(&calls, false)).await.unwrap();
    assert_eq!(calls.borrow().len(), 1, "an installed tool is reused");
}

/// prune: keeps the current and the most recent previous version; staging leftovers go
#[rt::test]
async fn prune_keeps_the_current_and_the_previous_version() {
    let root = temp_dir("orq-devices-npm-");
    for (version, mtime) in [("1.0.0", 1_000.0), ("1.1.0", 2_000.0), ("1.2.0", 3_000.0), ("2.0.0", 4_000.0)] {
        let sentinel = root.write(&format!("agent-device@{version}/{INSTALL_SENTINEL}"), "{}");
        fs::utimes(&sentinel, mtime, mtime).await.unwrap();
    }
    for dir in [".staging-agent-device@3.0.0-abc", "expo-device-hub@9"] {
        fs::mkdir(&root.join(dir), MkdirOptions::new()).await.unwrap();
    }
    let mut removed = prune_tool_versions(&root, "agent-device", "1.2.0").await.unwrap();
    removed.sort();
    assert_eq!(removed, [".staging-agent-device@3.0.0-abc", "agent-device@1.0.0", "agent-device@1.1.0"]);
    let mut left = fs::readdir(&root).await.unwrap();
    left.sort();
    assert_eq!(left, ["agent-device@1.2.0", "agent-device@2.0.0", "expo-device-hub@9"]);
}

/// locks: every pinned tool ships a lock of exactly its version (and the box lock pins both); no other version installs
#[rt::test]
async fn every_pinned_tool_ships_its_lock() {
    for (name, version) in DEVICE_TOOL_VERSIONS.iter() {
        let lock = tool_lock(name.as_str(), version).unwrap_or_else(|| panic!("{name}@{version} has a lock"));
        let parsed = json::parse(&lock.package_lock).unwrap();
        for (path, entry) in parsed["packages"].as_object().unwrap() {
            let given = |key: &str| entry.get(key).and_then(Value::as_str).is_some_and(|text| !text.is_empty());
            assert!(path.is_empty() || (given("integrity") && given("resolved")), "{path} is pinned with its integrity");
        }
        assert_eq!(tool_lock(name.as_str(), "0.0.1"), None);
    }
    let box_lock = BOX_TOOLS_LOCK.as_ref().expect("the box tools' lock");
    let package = json::parse(&box_lock.package_json).unwrap();
    let locked = json::parse(&box_lock.package_lock).unwrap();
    for (name, version) in DEVICE_TOOL_VERSIONS.iter() {
        assert_eq!(package["dependencies"][name.as_str()], version.as_str());
        assert_eq!(locked["packages"][format!("node_modules/{name}")]["version"], version.as_str());
    }
    let root = temp_dir("orq-devices-npm-");
    let refused = install(&root, "9.9.9", fake_npm(&Calls::default(), false)).await;
    assert!(refused.unwrap_err().message().contains("no lockfile"));
}
