//! Port of apps/daemon/src/devices/store.ts: the device service's tolerant stores (devices spec §11), on the desktop store's
//! model:
//!
//! - a missing file is an empty store that loaded cleanly;
//! - a file whose OUTER shape does not parse is moved aside to `<file>.corrupt-<stamp>` and the store is read-only until the
//!   next start, so nothing is ever written where the owner's data may have been; a file that cannot be read at all
//!   (permissions, I/O) is read-only too;
//! - records, fields and top-level keys this build cannot use are kept verbatim and written back;
//! - writes are chained and atomic (temp file + rename, 0600), and each serializes the state when it RUNS, so the last write
//!   always carries the latest state.
//!
//! [`DeviceSettingsStore`]: `devices.json`. [`DeviceLeaseStore`]: `device-leases.json`, the durable record of every live lease
//! (the service rebuilds its view from it after a restart). [`DevicePoolStore`]: `device-pool.json`, the pool's rentals,
//! learned capacity, drains and cache warms.
use orq_config_3::config_pkg::{
    DevicePoolState, DevicePoolStateFile, DevicesSettings, DevicesSettingsFile, DevicesSettingsPatch, StoredDeviceLease,
    create_default_device_pool_state_file, create_default_devices_settings_file,
};
use rt::Promise;
use rt::console::{Logger, console};
use rt::json::{Map, Value};
use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

/// Shared read-only / quarantine / write-chain behaviour.
struct TolerantJsonStore {
    file: String,
    logger: Rc<dyn Logger>,
    /// "device settings": what is read-only, in the log.
    what: &'static str,
    /// Why writes are refused this run, or `None`.
    read_only_reason: RefCell<Option<String>>,
    writes: RefCell<Promise<()>>,
}
impl TolerantJsonStore {
    fn new(file: String, logger: Option<Rc<dyn Logger>>, what: &'static str) -> Self {
        Self { file, logger: logger.unwrap_or_else(console), what, read_only_reason: RefCell::default(), writes: RefCell::new(Promise::resolved(())) }
    }
}

/// The constructor argument of [`DeviceSettingsStore`] and [`DeviceLeaseStore`].
#[derive(Clone, Default)]
pub struct DeviceStoreOptions {
    pub file: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `devices.json`: Settings → Devices.
pub struct DeviceSettingsStore {
    base: TolerantJsonStore,
    file: RefCell<DevicesSettingsFile>,
}
impl DeviceSettingsStore {
    pub fn new(options: DeviceStoreOptions) -> Rc<Self> {
        Rc::new(Self { base: TolerantJsonStore::new(options.file, options.logger, "device settings"), file: RefCell::new(create_default_devices_settings_file()) })
    }

    /// Read the file; never throws. The settings are the defaults when it is missing or unusable.
    pub async fn load(self: &Rc<Self>) -> DevicesSettings {
        todo!()
    }

    pub fn settings(&self) -> DevicesSettings {
        self.file.borrow().settings.clone()
    }

    /// Apply a validated patch and persist it. An error when the store is read-only (the owner's file was unreadable): a change
    /// that cannot be saved is refused rather than lost at the next restart. The write runs even when the future is dropped.
    pub async fn update(self: &Rc<Self>, patch: &DevicesSettingsPatch) -> rt::Result<DevicesSettings> {
        todo!()
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason.borrow().clone()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.writes.borrow().clone()
    }
}

/// `device-leases.json`: the live leases.
pub struct DeviceLeaseStore {
    base: TolerantJsonStore,
    rejected: RefCell<Vec<Value>>,
    extra: RefCell<Map<String, Value>>,
    snapshot: RefCell<Option<Rc<dyn Fn() -> Vec<StoredDeviceLease>>>>,
}
impl DeviceLeaseStore {
    pub fn new(options: DeviceStoreOptions) -> Rc<Self> {
        Rc::new(Self { base: TolerantJsonStore::new(options.file, options.logger, "device leases"), rejected: RefCell::default(), extra: RefCell::default(), snapshot: RefCell::default() })
    }

    /// Read the file; never throws. The leases returned are the usable ones.
    pub async fn load(self: &Rc<Self>) -> Vec<StoredDeviceLease> {
        todo!()
    }

    /// The leases every write serializes (set once by the service).
    pub fn set_snapshot(&self, snapshot: Rc<dyn Fn() -> Vec<StoredDeviceLease>>) {
        *self.snapshot.borrow_mut() = Some(snapshot);
    }

    /// Queue a write of the current snapshot (none before `set_snapshot`); it is queued now. Never rejects; a failure is logged.
    pub fn persist(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason.borrow().clone()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.writes.borrow().clone()
    }
}

/// The constructor argument of [`DevicePoolStore`].
#[derive(Clone, Default)]
pub struct DevicePoolStoreOptions {
    /// `None` keeps the records in memory only (a service built without a file).
    pub file: Option<String>,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `device-pool.json`: the pool's own record (rentals, learned capacity, drains, cache warms).
pub struct DevicePoolStore {
    base: TolerantJsonStore,
    file: RefCell<DevicePoolStateFile>,
    memory_only: bool,
}
impl DevicePoolStore {
    pub fn new(options: DevicePoolStoreOptions) -> Rc<Self> {
        let memory_only = options.file.is_none();
        let file = options.file.unwrap_or_else(|| "device-pool.json".into());
        Rc::new(Self { base: TolerantJsonStore::new(file, options.logger, "device pool records"), file: RefCell::new(create_default_device_pool_state_file()), memory_only })
    }

    /// Read the file; never throws. The state is empty when it is missing or unusable; read it with [`DevicePoolStore::state`].
    pub async fn load(self: &Rc<Self>) {
        todo!()
    }

    /// The live state. A borrow: never held over an await, a callback or another call into the pool.
    pub fn state(&self) -> Ref<'_, DevicePoolState> {
        Ref::map(self.file.borrow(), |file| &file.state)
    }

    /// The live state, to change in place, then [`DevicePoolStore::persist`]. Held as briefly as [`DevicePoolStore::state`].
    pub fn state_mut(&self) -> RefMut<'_, DevicePoolState> {
        RefMut::map(self.file.borrow_mut(), |file| &mut file.state)
    }

    /// Queue a write of the current state; it is queued now. Never rejects.
    pub fn persist(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason.borrow().clone()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.writes.borrow().clone()
    }
}
