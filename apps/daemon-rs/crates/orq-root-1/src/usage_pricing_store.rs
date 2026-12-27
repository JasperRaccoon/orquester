//! Port of apps/daemon/src/usage-pricing-store.ts: the user's model prices on disk (`<appdir>/daemon/usage-pricing.json`, 0600),
//! per-model rate overrides and "map to" aliases, installed into the pricing module at boot and on every edit.
//!
//! Reading is tolerant: an invalid entry is left out of the prices on its own, and is written back untouched with unknown fields
//! until an edit replaces it; a file that does not parse is moved aside (`<file>.corrupt-<ms>`) for the defaults.
use crate::agent_hooks::write_file_atomic;
use crate::usage_pricing::{UsagePricingConfig, aliases_have_cycle, pricing_table, set_usage_pricing_config};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{UsageModelRates, UsagePriceCurrency, UsagePriceModelInfo, UsagePriceUnit, UsagePricesResponse};
use orq_config_3::config_pkg::{
    USAGE_MODEL_ID_MAX, UsageModelRatesConfig, UsagePricingFile, UsagePricingPatch, normalize_usage_model_id, parse_usage_pricing_file, patch_usage_pricing_file,
    serialize_usage_pricing_file,
};
use rt::console::Logger;
use rt::json::{self, Value};
use rt::{Error, ErrorClass, Promise, fs, str16};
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
    fn class_name(&self) -> Cow<'static, str> {
        "UsagePricingValidationError".into()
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
    fn class_name(&self) -> Cow<'static, str> {
        "UsagePricingUnavailableError".into()
    }
}

fn invalid(message: impl Into<String>) -> Error {
    UsagePricingValidationError::new(message).into()
}

fn model_id(raw: &str) -> rt::Result<String> {
    normalize_usage_model_id(raw).ok_or_else(|| match str16::trim(raw) {
        "" => invalid("Enter a model ID."),
        _ => invalid(format!("Model IDs are at most {USAGE_MODEL_ID_MAX} characters.")),
    })
}

/// One override of a patch. An omitted `input` or `output` keeps the model's saved one (an override that is new needs both);
/// omitted cache rates are automatic again.
fn override_rates(model: &str, value: &Value, saved: Option<&UsageModelRatesConfig>) -> rt::Result<UsageModelRatesConfig> {
    let Some(value) = value.as_object() else {
        return Err(invalid(format!("The price of {model} must be an object of rates.")));
    };
    let rate = |field: &str| match value.get(field) {
        None => Ok(None),
        Some(rate) => match rate.as_f64().filter(|rate| rate.is_finite() && *rate >= 0.0) {
            Some(rate) => Ok(Some(rate)),
            None => Err(invalid(format!("The {field} price of {model} must be a number of at least 0."))),
        },
    };
    let (input, output) = (rate("input")?, rate("output")?);
    let (cache_read, cache_write_5m, cache_write_1h) = (rate("cacheRead")?, rate("cacheWrite5m")?, rate("cacheWrite1h")?);
    match (input.or(saved.map(|saved| saved.input)), output.or(saved.map(|saved| saved.output))) {
        (Some(input), Some(output)) => Ok(UsageModelRatesConfig { input, output, cache_read, cache_write_5m, cache_write_1h }),
        _ => Err(invalid(format!("{model} needs an input and an output price."))),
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
        let path = &self.opts.path;
        let text = match fs::read_file_to_string(path).await {
            Ok(text) => Some(text),
            Err(error) => {
                if error.code() != Some("ENOENT") {
                    self.read_only.set(true);
                    let why = error.code().map_or_else(|| error.to_string(), str::to_owned);
                    self.warn(&format!("usage prices: could not read {path} ({why}); using the built-in prices, and edits are not saved"));
                }
                None
            }
        };
        if let Some(text) = text {
            match json::parse(&text) {
                Ok(raw) => {
                    self.file.replace(parse_usage_pricing_file(&raw));
                }
                Err(_) => {
                    let aside = format!("{path}.corrupt-{}", self.opts.now.as_ref().map_or_else(rt::time::now_ms, |now| now()));
                    if fs::rename(path, &aside).await.is_ok() {
                        self.warn(&format!("usage prices: {path} did not parse; moved aside to {aside}"));
                    } else {
                        self.read_only.set(true);
                        self.warn(&format!("usage prices: {path} did not parse and could not be moved aside; using the built-in prices, and edits are not saved"));
                    }
                }
            }
        }
        set_usage_pricing_config(self.config());
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    /// The prices as loaded and edited.
    pub fn config(&self) -> UsagePricingConfig {
        let file = self.file.borrow();
        let rates = |rates: &UsageModelRatesConfig| UsageModelRates {
            input: rates.input,
            output: rates.output,
            cache_read: rates.cache_read,
            cache_write5m: rates.cache_write_5m,
            cache_write1h: rates.cache_write_1h,
        };
        UsagePricingConfig { overrides: file.overrides.iter().map(|(model, own)| (model.clone(), rates(own))).collect(), aliases: file.aliases.clone() }
    }

    /// Apply a `UsagePricesPatch` as it came off the wire (`null` removes an entry): validate the whole result, persist it, then
    /// install it, so every later estimate is repriced. [`UsagePricingValidationError`], changing nothing, when the patch is
    /// invalid; [`UsagePricingUnavailableError`] when the file could not be read at boot. Starts now; edits are applied one at a
    /// time.
    pub fn update(self: &Rc<Self>, patch: Value) -> Promise<rt::Result<UsagePricingConfig>> {
        let (this, previous) = (self.clone(), self.writes.borrow().clone());
        let run = rt::spawn(async move {
            previous.await;
            this.apply(&patch).await
        });
        let settled = run.clone();
        self.writes.replace(rt::spawn(async move {
            let _ = settled.await;
        }));
        run
    }

    /// The `GET/PUT /api/usage/prices` answer; `seen_models` come from the usage ledger.
    pub fn response(&self, seen_models: Vec<UsagePriceModelInfo>) -> UsagePricesResponse {
        let UsagePricingConfig { overrides, aliases } = self.config();
        UsagePricesResponse { currency: UsagePriceCurrency::Usd, unit: UsagePriceUnit::PerMillionTokens, builtin: pricing_table(), overrides, aliases, seen_models }
    }

    async fn apply(&self, patch: &Value) -> rt::Result<UsagePricingConfig> {
        if self.read_only.get() {
            return Err(UsagePricingUnavailableError::new(
                "Prices can't be saved: the daemon could not read its prices file at start (see its log). Fix the file and restart the daemon.",
            )
            .into());
        }
        let Some(patch) = patch.as_object() else {
            return Err(invalid("The body must be an object of overrides and aliases."));
        };
        let file = self.file.borrow().clone();
        let mut overrides: IndexMap<String, Option<UsageModelRatesConfig>> = IndexMap::new();
        let mut aliases: IndexMap<String, Option<String>> = IndexMap::new();
        // The rates each edit left out and its entry keeps.
        let mut kept: IndexMap<String, Vec<&str>> = IndexMap::new();
        if let Some(edits) = patch.get("overrides") {
            let Some(edits) = edits.as_object() else {
                return Err(invalid("overrides must be an object."));
            };
            for (raw, value) in edits {
                let model = model_id(raw)?;
                let next = if value.is_null() {
                    None
                } else {
                    // Another spelling of the same id earlier in this patch counts as saved.
                    let saved = overrides.get(&model).map_or_else(|| file.overrides.get(&model), Option::as_ref);
                    let rates = override_rates(&model, value, saved)?;
                    kept.insert(model.clone(), ["input", "output"].into_iter().filter(|field| value.get(field).is_none()).collect());
                    Some(rates)
                };
                overrides.insert(model, next);
            }
        }
        if let Some(edits) = patch.get("aliases") {
            let Some(edits) = edits.as_object() else {
                return Err(invalid("aliases must be an object."));
            };
            for (raw, value) in edits {
                let model = model_id(raw)?;
                if value.is_null() {
                    aliases.insert(model, None);
                    continue;
                }
                let Some(value) = value.as_str() else {
                    return Err(invalid(format!("The mapping of {model} must be a model ID.")));
                };
                let target = model_id(value)?;
                if target == model {
                    return Err(invalid("Map to a different model."));
                }
                aliases.insert(model, Some(target));
            }
        }
        let mut next = patch_usage_pricing_file(&file, &UsagePricingPatch { overrides: Some(overrides), aliases: Some(aliases) });
        if aliases_have_cycle(&next.aliases) {
            return Err(invalid("Mappings can't form a cycle."));
        }
        // As TS writes an entry: the rates the edit gave, then the kept ones.
        for (model, fields) in &kept {
            if let Some(Value::Object(entry)) = next.raw.overrides.get_mut(model) {
                for field in fields {
                    if let Some(rate) = json::delete(entry, field) {
                        entry.insert((*field).to_owned(), rate);
                    }
                }
            }
        }
        write_file_atomic(&self.opts.path, &format!("{}\n", json::stringify_pretty(&serialize_usage_pricing_file(&next), 2)), 0o600, false, Default::default()).await?;
        self.file.replace(next);
        set_usage_pricing_config(self.config());
        Ok(self.config())
    }
}

#[cfg(test)]
#[path = "usage_pricing_store_test.rs"]
mod usage_pricing_store_test;
