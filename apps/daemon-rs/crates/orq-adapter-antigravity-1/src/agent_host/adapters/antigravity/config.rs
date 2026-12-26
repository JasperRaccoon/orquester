//! Port of apps/daemon/src/agent-host/adapters/antigravity/config.ts
//!
//! Antigravity adapter: the session's pickers (model, thinking level, mode), the model catalogue read off them, and applying a selection.
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{NewSessionResponse, SessionUpdate};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::AcpPeer;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, ProviderModel, ProviderModelAutoCompact, RuntimeMode, SlashCommand};
use rt::Result;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// The model that leaves the choice to the CLI, and the whole catalogue until one was read.
pub static DEFAULT_MODEL: LazyLock<ProviderModel> = LazyLock::new(|| ProviderModel {
    slug: "default".to_owned(),
    name: "Antigravity default".to_owned(),
    is_default: Some(true),
    capabilities: None,
    auto_compact: Some(ProviderModelAutoCompact { key: "default".to_owned(), ..Default::default() }),
    ..Default::default()
});

/// One value of a [`Picker`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct Choice {
    value: String,
    name: String,
}

/// One `select` config option, kept under its category, else its id.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Picker {
    id: String,
    current: String,
    choices: Vec<Choice>,
}

/// agy returns the thinking levels of the selected model only. Keep the choices per model.
///
/// Shared with the peer's notification handler, which may change it while a call here waits: no borrow is held across an `.await`.
#[derive(Default)]
pub struct AntigravityConfig {
    pickers: RefCell<IndexMap<String, Picker>>,
    /// By model value, in the order first seen.
    catalog: RefCell<IndexMap<String, ProviderModel>>,
    /// Counts the reads of a config option list: a newer `config_option_update` takes precedence over an older answer.
    revision: Cell<u64>,
    slash_commands: RefCell<Vec<SlashCommand>>,
}

impl AntigravityConfig {
    /// Nothing read yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The session's current model, once the CLI named it.
    pub fn model(&self) -> Option<String> {
        self.pickers.borrow().get("model").map(|picker| picker.current.clone())
    }

    /// The catalogue; [`DEFAULT_MODEL`] alone until one was read.
    pub fn models(&self) -> Vec<ProviderModel> {
        let catalog = self.catalog.borrow();
        if catalog.is_empty() { vec![DEFAULT_MODEL.clone()] } else { catalog.values().cloned().collect() }
    }

    /// The commands the CLI last advertised, without their leading `/`.
    pub fn slash_commands(&self) -> Vec<SlashCommand> {
        self.slash_commands.borrow().clone()
    }

    /// Take a session update that is about the configuration; `false` for any other, which the caller handles.
    pub fn update(&self, update: &SessionUpdate) -> bool {
        todo!()
    }

    /// Read a session answer's `configOptions`; one without any changes nothing. TS's `null` answer is `NewSessionResponse::default()`.
    pub fn load(&self, response: &NewSessionResponse) {
        todo!()
    }

    /// Set the session's model, thinking level and mode to the turn's. `Err` when the CLI does not offer, refuses or does not apply one.
    pub async fn apply(&self, peer: &Rc<AcpPeer>, session_id: &str, selection: &ModelSelection, runtime_mode: RuntimeMode, plan: bool) -> Result<()> {
        todo!()
    }

    /// Select every model once, to read its thinking levels, then the original again. Only on a disposable catalog session, never on a user's
    /// conversation.
    pub async fn discover_levels(&self, peer: &Rc<AcpPeer>, session_id: &str) -> Result<()> {
        todo!()
    }
}
