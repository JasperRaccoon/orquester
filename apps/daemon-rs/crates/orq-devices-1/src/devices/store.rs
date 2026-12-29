//! Port of apps/daemon/src/devices/store.ts: the device service's tolerant stores ([`TolerantJsonStore`]): records, fields and
//! top-level keys this build cannot use are kept verbatim and written back.
//!
//! [`DeviceSettingsStore`]: `devices.json`. [`DeviceLeaseStore`]: `device-leases.json`, the durable record of every live lease
//! (the service rebuilds its view from it after a restart). [`DevicePoolStore`]: `device-pool.json`, the pool's rentals,
//! learned capacity, drains and cache warms.
use orq_config_3::config_pkg::{
    DEVICE_LEASES_VERSION, DeviceLeasesFile, DevicePoolState, DevicePoolStateFile, DevicesSettings, DevicesSettingsFile, DevicesSettingsPatch, StoredDeviceLease,
    create_default_device_leases_file, create_default_device_pool_state_file, create_default_devices_settings_file, merge_devices_settings,
    parse_device_leases_file, parse_device_pool_state_file, parse_devices_settings_file, serialize_device_leases_file, serialize_device_pool_state_file,
    serialize_devices_settings_file,
};
use orq_root_1::tolerant_json_store::{SavedState, TolerantJsonStore};
use rt::Promise;
use rt::console::Logger;
use rt::json::{Map, Value};
use std::cell::{Ref, RefCell, RefMut};
use std::rc::Rc;

/// The constructor argument of [`DeviceSettingsStore`] and [`DeviceLeaseStore`].
#[derive(Clone, Default)]
pub struct DeviceStoreOptions {
    pub file: String,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// `devices.json`: Settings → Devices.
pub struct DeviceSettingsStore {
    base: Rc<TolerantJsonStore>,
    state: Rc<SavedState<DevicesSettingsFile>>,
}
impl DeviceSettingsStore {
    pub fn new(options: DeviceStoreOptions) -> Rc<Self> {
        Rc::new(Self { base: TolerantJsonStore::new(options.file, options.logger, "device settings"), state: SavedState::new(create_default_devices_settings_file()) })
    }

    /// Read the file; never throws. The settings are the defaults when it is missing or unusable.
    pub async fn load(self: &Rc<Self>) -> DevicesSettings {
        self.base
            .read(
                |value| {
                    self.state.reset(parse_devices_settings_file(value)?);
                    Ok(())
                },
                || self.state.reset(create_default_devices_settings_file()),
            )
            .await;
        self.settings()
    }

    pub fn settings(&self) -> DevicesSettings {
        self.state.current().settings.clone()
    }

    /// Apply a validated patch and persist it. An error when the store is read-only (the owner's file was unreadable) or the
    /// write failed: a change that cannot be saved is refused rather than lost at the next restart. The write runs even when the future is dropped.
    pub async fn update(self: &Rc<Self>, patch: &DevicesSettingsPatch) -> rt::Result<DevicesSettings> {
        if let Some(reason) = self.read_only_reason() {
            return Err(rt::Error::new(format!("Device settings cannot be saved: {reason}.")));
        }
        let mut file = (*self.state.current()).clone();
        // A machine the patch names (set or forgotten) is no longer one of the entries kept verbatim.
        let named = patch.research.as_ref().and_then(|research| research.vphone_hosts.as_ref());
        if let (Some(dropped), Some(named)) = (file.dropped_vphone_hosts.as_mut(), named) {
            dropped.retain(|key, _| !named.contains_key(key));
        }
        file.dropped_vphone_hosts = file.dropped_vphone_hosts.take().filter(|keep| !keep.is_empty());
        file.settings = merge_devices_settings(&file.settings, patch);
        self.state.change(file);
        let saved = self.base.save_change(&self.state, serialize_devices_settings_file).await;
        saved.map_err(|error| rt::Error::new(format!("Device settings cannot be saved: {}.", error.message())))?;
        Ok(self.settings())
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
    }
}

/// `device-leases.json`: the live leases.
pub struct DeviceLeaseStore {
    base: Rc<TolerantJsonStore>,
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
        let leases: RefCell<Vec<StoredDeviceLease>> = RefCell::default();
        self.base
            .read(
                |value| {
                    let file = parse_device_leases_file(value)?;
                    let rejected = file.rejected.len();
                    *leases.borrow_mut() = file.leases;
                    *self.rejected.borrow_mut() = file.rejected;
                    *self.extra.borrow_mut() = file.extra;
                    if rejected > 0 {
                        self.base.logger.warn(&format!("device-leases.json: {rejected} lease record(s) this build cannot read are kept in the file untouched."));
                    }
                    Ok(())
                },
                || {
                    leases.borrow_mut().clear();
                    let empty = create_default_device_leases_file();
                    *self.rejected.borrow_mut() = empty.rejected;
                    *self.extra.borrow_mut() = empty.extra;
                },
            )
            .await;
        leases.into_inner()
    }

    /// The leases every write serializes (set once by the service).
    pub fn set_snapshot(&self, snapshot: Rc<dyn Fn() -> Vec<StoredDeviceLease>>) {
        *self.snapshot.borrow_mut() = Some(snapshot);
    }

    /// Queue a write of the current snapshot (none before `set_snapshot`); it is queued now. Never rejects; a failure is logged.
    pub fn persist(self: &Rc<Self>) -> Promise<()> {
        let Some(snapshot) = self.snapshot.borrow().clone() else { return self.flush() };
        let this = self.clone();
        self.base.queue_write(move || {
            let leases = snapshot();
            serialize_device_leases_file(&DeviceLeasesFile {
                version: DEVICE_LEASES_VERSION,
                leases,
                rejected: this.rejected.borrow().clone(),
                extra: this.extra.borrow().clone(),
            })
        })
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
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
    base: Rc<TolerantJsonStore>,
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
        if self.memory_only {
            return;
        }
        self.base
            .read(
                |value| {
                    *self.file.borrow_mut() = parse_device_pool_state_file(value)?;
                    Ok(())
                },
                || *self.file.borrow_mut() = create_default_device_pool_state_file(),
            )
            .await;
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
        if self.memory_only {
            return self.flush();
        }
        let this = self.clone();
        self.base.queue_write(move || serialize_device_pool_state_file(&this.file.borrow()))
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
