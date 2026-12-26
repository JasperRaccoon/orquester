//! Port of apps/daemon/src/usage-pricing-store.ts: the user's model prices on disk (`<appdir>/daemon/usage-pricing.json`, 0600),
//! per-model rate overrides and "map to" aliases, installed into the pricing module at boot and on every edit.
//!
//! Reading is tolerant: an invalid entry is left out of the prices on its own, and is written back untouched with unknown fields
//! until an edit replaces it; a file that does not parse is moved aside (`<file>.corrupt-<ms>`) for the defaults.
use crate::usage_pricing::UsagePricingConfig;
use orq_api_5::api_pkg::{UsagePriceModelInfo, UsagePricesResponse};
use orq_config_3::config_pkg::UsagePricingFile;
use rt::console::Logger;
use rt::json::Value;
use rt::{ErrorClass, Promise};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A price edit the daemon refuses; `message` is shown to the user as is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsagePricingValidationError {
    pub message: String,
}
impl UsagePricingValidationError {
    /// `error.code`.
    pub const CODE: &'static str = "INVALID_REQUEST";
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for UsagePricingValidationError {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(Self::CODE.into())
    }
}

/// The prices file could not be read at boot: an edit would replace the user's prices, so none is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsagePricingUnavailableError {
    pub message: String,
}
impl UsagePricingUnavailableError {
    /// `error.code`.
    pub const CODE: &'static str = "UNAVAILABLE";
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for UsagePricingUnavailableError {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(Self::CODE.into())
    }
}

/// The constructor argument of [`UsagePricingStore`].
#[derive(Clone, Default)]
pub struct UsagePricingStoreOptions {
    pub path: String,
    /// `Date.now` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Silent when `None`; only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The prices file: loaded once at boot, then the only writer of the installed prices.
pub struct UsagePricingStore {
    opts: UsagePricingStoreOptions,
    file: RefCell<UsagePricingFile>,
    /// The file could not be read (or a corrupt one moved aside): writing it would lose the user's prices.
    read_only: Cell<bool>,
    /// The edits, one after the other.
    writes: RefCell<Promise<()>>,
}

impl UsagePricingStore {
    pub fn new(opts: UsagePricingStoreOptions) -> Rc<Self> {
        Rc::new(Self { opts, file: RefCell::default(), read_only: Cell::new(false), writes: RefCell::new(Promise::resolved(())) })
    }

    /// Read the file and install its prices. A missing file is no prices yet; one that can't be read (EACCES, EIO) is the
    /// defaults, and edits are refused until a restart reads it.
    pub async fn load(&self) {
        todo!()
    }

    /// The prices as loaded and edited.
    pub fn config(&self) -> UsagePricingConfig {
        todo!()
    }

    /// Apply a `UsagePricesPatch` as it came off the wire (`null` removes an entry): validate the whole result, persist it, then
    /// install it, so every later estimate is repriced. [`UsagePricingValidationError`], changing nothing, when the patch is
    /// invalid; [`UsagePricingUnavailableError`] when the file could not be read at boot. Starts now; edits are applied one at a
    /// time.
    pub fn update(self: &Rc<Self>, patch: Value) -> Promise<rt::Result<UsagePricingConfig>> {
        todo!()
    }

    /// The `GET/PUT /api/usage/prices` answer; `seen_models` come from the usage ledger.
    pub fn response(&self, seen_models: Vec<UsagePriceModelInfo>) -> UsagePricesResponse {
        todo!()
    }
}
