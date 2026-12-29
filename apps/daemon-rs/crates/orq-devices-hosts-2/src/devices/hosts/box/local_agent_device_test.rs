//! Port of apps/daemon/src/devices/hosts/box/local-agent-device.test.ts.
use super::*;
use async_trait::async_trait;
use orq_devices_1::devices::host::ProgressFn;
use orq_devices_2::devices::toolchain::{AndroidSdkStatus, DeviceToolStatus};
use rt::testing::temp_dir;

/// uses the pinned layout under devicesToolsDir once its install completed
#[rt::test]
async fn uses_the_pinned_layout_under_devices_tools_dir_once_its_install_completed() {
    let app_dir = temp_dir("orq-local-ad-");
    let dir = format!("daemon/devices/tools/agent-device@{}", *VERSION);
    let entry = format!("{dir}/node_modules/agent-device/bin/agent-device.mjs");
    let sentinel = format!("{dir}/.install-complete");
    app_dir.write(&entry, "");
    assert_eq!(local_agent_device_entry(app_dir.path(), None), None, "no sentinel: an interrupted install");
    app_dir.write(&sentinel, "0.0.1");
    assert_eq!(local_agent_device_entry(app_dir.path(), None), None, "another version's sentinel");
    app_dir.write(&sentinel, VERSION.as_str());
    let entry = app_dir.join(&entry);
    assert_eq!(local_agent_device_entry(app_dir.path(), None).as_ref(), Some(&entry));
    let input = EnsureLocalAgentDeviceInput { app_dir: app_dir.path().to_owned(), toolchain: None, signal: AbortSignal::never() };
    assert_eq!(ensure_local_agent_device(input).await.unwrap(), entry);
}

/// A toolchain whose install runs until [`Self::finish`] or its signal's abort.
#[derive(Default)]
struct HeldToolchain {
    entry: String,
    running: RefCell<Vec<(AbortSignal, Deferred<()>)>>,
    installed: Cell<bool>,
}
impl HeldToolchain {
    fn finish(&self) {
        self.installed.set(true);
        let done = self.running.borrow().last().unwrap().1.clone();
        done.resolve(());
    }
}
#[async_trait(?Send)]
impl DeviceToolchain for HeldToolchain {
    async fn tools(&self) -> rt::Result<Vec<DeviceToolStatus>> {
        Err(Error::new("not in this test"))
    }
    async fn ensure_tool(&self, _: DeviceToolName, signal: &AbortSignal, _: Option<ProgressFn>) -> rt::Result<String> {
        let done = Deferred::new();
        self.running.borrow_mut().push((signal.clone(), done.clone()));
        let stop = done.clone();
        signal.on_abort(move |_| {
            stop.resolve(());
        });
        done.promise().await;
        signal.throw_if_aborted()?;
        Ok(self.entry.clone())
    }
    fn tool_bin(&self, _: DeviceToolName) -> Option<String> {
        self.installed.get().then(|| self.entry.clone())
    }
    async fn android_status(&self, _: &[String]) -> rt::Result<AndroidSdkStatus> {
        Err(Error::new("not in this test"))
    }
}

/// one caller cancelling a shared install ends only its own wait; the install stops with its last caller
#[rt::test]
async fn one_caller_cancelling_a_shared_install_ends_only_its_own_wait_the_install_stops_with_its_last_caller() {
    let app_dir = temp_dir("orq-local-ad-");
    let entry = app_dir.write("agent-device.mjs", "");
    let toolchain = Rc::new(HeldToolchain { entry: entry.clone(), ..Default::default() });
    let ensure = |caller: &AbortController| {
        let input = EnsureLocalAgentDeviceInput {
            app_dir: app_dir.path().to_owned(),
            toolchain: Some(toolchain.clone()),
            signal: caller.signal(),
        };
        ensure_local_agent_device(input)
    };

    let alone = AbortController::new();
    let cancelled = ensure(&alone);
    alone.abort();
    assert_eq!(cancelled.await.unwrap_err().name(), "AbortError");
    assert!(toolchain.running.borrow()[0].0.aborted());

    let (first, other) = (AbortController::new(), AbortController::new());
    let first_wait = ensure(&first);
    let second = ensure(&other);
    assert_eq!(toolchain.running.borrow().len(), 2, "the second caller joins");
    first.abort();
    assert_eq!(first_wait.await.unwrap_err().name(), "AbortError");
    toolchain.finish();
    assert_eq!(second.await.unwrap(), entry);
}
