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
    DEVICE_LEASES_VERSION, DeviceLeasesFile, DevicePoolState, DevicePoolStateFile, DevicesSettings, DevicesSettingsFile, DevicesSettingsPatch, StoredDeviceLease,
    create_default_device_leases_file, create_default_device_pool_state_file, create_default_devices_settings_file, merge_devices_settings,
    parse_device_leases_file, parse_device_pool_state_file, parse_devices_settings_file, serialize_device_leases_file, serialize_device_pool_state_file,
    serialize_devices_settings_file,
};
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::{Logger, console};
use rt::json::{Map, Value, stringify_pretty};
use rt::{Promise, fs};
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

    /// Read the file and hand its value to `accept` (which may fail: the file is then quarantined). Never fails.
    async fn read(&self, accept: impl FnOnce(&Value) -> rt::Result<()>, reset: impl Fn()) {
        *self.read_only_reason.borrow_mut() = None;
        reset();
        match read_json(&self.file).await {
            JsonRead::Missing => {}
            JsonRead::Unreadable(code) => self.refuse_writes(format!("{} could not be read ({code})", self.name())),
            JsonRead::Corrupt(detail) => self.quarantine(&detail).await,
            JsonRead::Value(value) => {
                if let Err(error) = accept(&value) {
                    reset();
                    self.quarantine(error.message()).await;
                }
            }
        }
    }

    /// Queue an atomic write of `serialize()` (called when the write runs: never before the current synchronous work ends).
    /// Never rejects.
    fn queue_write(self: &Rc<Self>, serialize: impl FnOnce() -> Map<String, Value> + 'static) -> Promise<()> {
        let (this, previous) = (self.clone(), self.flush());
        let write = rt::spawn(async move {
            previous.await;
            rt::promise::tick().await;
            if this.read_only_reason.borrow().is_some() {
                return;
            }
            let text = format!("{}\n", stringify_pretty(&serialize(), 2));
            if let Err(error) = write_file_atomic(&this.file, &text, 0o600, false, WriteFileAtomicOptions::default()).await {
                this.logger.error(&format!("Failed to write {} {error:?}", this.name()));
            }
        });
        self.writes.replace(write.clone());
        write
    }

    /// Resolves once every queued write has run.
    fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    fn name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }

    fn refuse_writes(&self, reason: String) {
        *self.read_only_reason.borrow_mut() = Some(reason.clone());
        self.logger.error(&format!("{reason}; {} are read-only until the next start.", self.what));
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.file, rt::date::now_iso().replace([':', '.'], "-"));
        let reason = match fs::rename(&self.file, &aside).await {
            Ok(()) => format!("{} was corrupt ({detail}) and was moved to {aside}", self.name()),
            Err(error) => format!("{} is corrupt ({detail}) and could not be moved aside ({})", self.name(), error.code().unwrap_or("unknown error")),
        };
        self.refuse_writes(reason);
    }
}

enum JsonRead {
    Value(Value),
    Missing,
    /// The errno.
    Unreadable(String),
    /// Not JSON.
    Corrupt(String),
}

/// Read a JSON file.
async fn read_json(file: &str) -> JsonRead {
    let text = match fs::read_file_to_string(file).await {
        Ok(text) => text,
        Err(error) if error.code() == Some("ENOENT") => return JsonRead::Missing,
        Err(error) => return JsonRead::Unreadable(error.code().unwrap_or("unknown error").to_owned()),
    };
    match rt::json::parse(&text) {
        Ok(value) => JsonRead::Value(value),
        Err(error) => JsonRead::Corrupt(format!("not JSON: {}", error.message())),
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
    base: Rc<TolerantJsonStore>,
    file: RefCell<DevicesSettingsFile>,
}
impl DeviceSettingsStore {
    pub fn new(options: DeviceStoreOptions) -> Rc<Self> {
        Rc::new(Self { base: Rc::new(TolerantJsonStore::new(options.file, options.logger, "device settings")), file: RefCell::new(create_default_devices_settings_file()) })
    }

    /// Read the file; never throws. The settings are the defaults when it is missing or unusable.
    pub async fn load(self: &Rc<Self>) -> DevicesSettings {
        self.base
            .read(
                |value| {
                    *self.file.borrow_mut() = parse_devices_settings_file(value)?;
                    Ok(())
                },
                || *self.file.borrow_mut() = create_default_devices_settings_file(),
            )
            .await;
        self.settings()
    }

    pub fn settings(&self) -> DevicesSettings {
        self.file.borrow().settings.clone()
    }

    /// Apply a validated patch and persist it. An error when the store is read-only (the owner's file was unreadable): a change
    /// that cannot be saved is refused rather than lost at the next restart. The write runs even when the future is dropped.
    pub async fn update(self: &Rc<Self>, patch: &DevicesSettingsPatch) -> rt::Result<DevicesSettings> {
        if let Some(reason) = self.read_only_reason() {
            return Err(rt::Error::new(format!("Device settings cannot be saved: {reason}.")));
        }
        {
            let mut file = self.file.borrow_mut();
            // A machine the patch names (set or forgotten) is no longer one of the entries kept verbatim.
            let named = patch.research.as_ref().and_then(|research| research.vphone_hosts.as_ref());
            if let (Some(dropped), Some(named)) = (file.dropped_vphone_hosts.as_mut(), named) {
                dropped.retain(|key, _| !named.contains_key(key));
            }
            file.dropped_vphone_hosts = file.dropped_vphone_hosts.take().filter(|keep| !keep.is_empty());
            file.settings = merge_devices_settings(&file.settings, patch);
        }
        let this = self.clone();
        self.base.queue_write(move || serialize_devices_settings_file(&this.file.borrow())).await;
        Ok(self.settings())
    }

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason.borrow().clone()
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
        Rc::new(Self { base: Rc::new(TolerantJsonStore::new(options.file, options.logger, "device leases")), rejected: RefCell::default(), extra: RefCell::default(), snapshot: RefCell::default() })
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
        self.base.read_only_reason.borrow().clone()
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
        Rc::new(Self { base: Rc::new(TolerantJsonStore::new(file, options.logger, "device pool records")), file: RefCell::new(create_default_device_pool_state_file()), memory_only })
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

    /// Why writes are refused this run, or `None`.
    pub fn read_only_reason(&self) -> Option<String> {
        self.base.read_only_reason.borrow().clone()
    }

    /// Resolves once every queued write has run.
    pub fn flush(&self) -> Promise<()> {
        self.base.flush()
    }
}

#[cfg(test)]
#[path = "store_test.rs"]
mod store_test;
