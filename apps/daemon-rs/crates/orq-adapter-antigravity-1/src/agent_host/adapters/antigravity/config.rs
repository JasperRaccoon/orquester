//! Port of apps/daemon/src/agent-host/adapters/antigravity/config.ts
//!
//! Antigravity adapter: the session's pickers (model, thinking level, mode), the model catalogue read off them, and applying a selection.
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::{AcpPeer, AcpRequestOptions};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ModelCapabilities, ModelSelection, ProviderModel, ProviderModelAutoCompact, ProviderOptionChoice, RuntimeMode, SelectProviderOptionDescriptor,
    SlashCommand, SlashCommandInput,
};
use rt::{Error, Result, json, str16};
use serde::Deserialize;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;
use zod::z;

zod::schema! {
    static CHOICE = z::object([("value", z::string().min(1)), ("name", z::string().min(1))]);
    static SELECT = z::object([
        ("type", z::literal("select")),
        ("id", z::string().min(1)),
        ("category", z::string().nullish()),
        ("currentValue", z::string()),
        ("options", z::array(z::union([CHOICE.clone(), z::object([("options", z::array(CHOICE.clone()))])]))),
    ]);
}

/// [`SELECT`]'s output.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Select {
    id: String,
    category: Option<String>,
    current_value: String,
    options: Vec<SelectRow>,
}

/// One row of a select's options: a choice, or a group of them.
#[derive(Deserialize)]
#[serde(untagged)]
enum SelectRow {
    Group { options: Vec<Choice> },
    Choice(Choice),
}

/// `value.key` of a frame TS reads unchecked: a `TypeError` where `value` is `undefined` or `null`.
pub(super) fn property<'v>(value: Option<&'v Value>, key: &str) -> Result<Option<&'v Value>> {
    match value {
        None => Err(Error::type_error(format!("Cannot read properties of undefined (reading '{key}')"))),
        Some(Value::Null) => Err(Error::type_error(format!("Cannot read properties of null (reading '{key}')"))),
        Some(value) => Ok(value.get(key)),
    }
}

/// The model that leaves the choice to the CLI, and the whole catalogue until one was read.
pub static DEFAULT_MODEL: LazyLock<ProviderModel> = LazyLock::new(|| ProviderModel {
    slug: "default".to_owned(),
    name: "Antigravity default".to_owned(),
    is_default: Some(true),
    capabilities: None,
    auto_compact: Some(ProviderModelAutoCompact { key: "default".to_owned(), ..Default::default() }),
    origin: rt::Origin::ordered(&["slug", "name", "isDefault", "capabilities", "autoCompact"]),
    ..Default::default()
});

/// One value of a [`Picker`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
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

    /// Take a session update that is about the configuration; `false` for any other, which the caller handles. `update` is the frame's own
    /// object; `Err` for one TS throws at, which the peer warns about.
    pub fn update(&self, update: Option<&Value>) -> Result<bool> {
        match property(update, "sessionUpdate")?.and_then(Value::as_str) {
            Some("config_option_update") => {
                self.read(property(update, "configOptions")?);
                Ok(true)
            }
            Some("current_mode_update") => {
                if let Some(mode) = self.pickers.borrow_mut().get_mut("mode") {
                    mode.current = property(update, "currentModeId")?.and_then(Value::as_str).unwrap_or_default().to_owned();
                }
                Ok(true)
            }
            Some("available_commands_update") => {
                let commands = property(update, "availableCommands")?;
                let _ = property(commands, "flatMap")?;
                let Some(commands) = commands.and_then(Value::as_array) else {
                    return Err(Error::type_error("update.availableCommands.flatMap is not a function"));
                };
                let mut slash_commands = Vec::new();
                for command in commands {
                    let name = property(Some(command), "name")?.and_then(Value::as_str);
                    let Some(name) = name.filter(|name| !str16::trim(name).is_empty()) else { continue };
                    let hint = json::non_empty(json::get_str(command, &["input", "hint"]));
                    let mut row = json!({ "name": name.strip_prefix('/').unwrap_or(name) });
                    // As the CLI sent it, a `null` too.
                    if let Some(description) = command.get("description") {
                        row["description"] = description.clone();
                    }
                    if let Some(hint) = hint {
                        row["input"] = json!({ "hint": hint });
                    }
                    slash_commands.push(SlashCommand::from_json(&row)?);
                }
                self.slash_commands.replace(slash_commands);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn read(&self, options: Option<&Value>) {
        let Some(options) = options.and_then(Value::as_array) else { return };
        self.revision.set(self.revision.get() + 1);
        let mut pickers = self.pickers.borrow_mut();
        pickers.clear();
        for raw in options {
            let Ok(Select { id, category, current_value, options }) = SELECT.safe_parse_as::<Select>(raw) else { continue };
            let choices = options
                .into_iter()
                .flat_map(|row| match row {
                    SelectRow::Group { options } => options,
                    SelectRow::Choice(choice) => vec![choice],
                })
                .collect();
            let key = category.filter(|category| !category.is_empty()).unwrap_or_else(|| id.clone());
            pickers.insert(key, Picker { id, current: current_value, choices });
        }
        let Some(model) = pickers.get("model") else { return };
        let effort = pickers.get("thought_level");
        let mut catalog = self.catalog.borrow_mut();
        let defaults = catalog.is_empty();
        for Choice { value, name } in &model.choices {
            let existing = catalog.get(value);
            let is_default = if defaults { Some(*value == model.current) } else { existing.and_then(|existing| existing.is_default) };
            let capabilities = if *value != model.current {
                existing.and_then(|existing| existing.capabilities.clone())
            } else {
                effort.map(|effort| ModelCapabilities {
                    option_descriptors: Some(vec![
                        SelectProviderOptionDescriptor {
                            id: "thought_level".to_owned(),
                            label: "Thinking level".to_owned(),
                            current_value: Some(effort.current.clone()),
                            options: effort
                                .choices
                                .iter()
                                .map(|option| ProviderOptionChoice {
                                    id: option.value.clone(),
                                    label: option.name.clone(),
                                    description: None,
                                    is_default: Some(option.value == effort.current),
                                    origin: rt::Origin::new(),
                                })
                                .collect(),
                            origin: rt::Origin::ordered(&["type", "id", "label", "currentValue", "options"]),
                            ..Default::default()
                        }
                        .into(),
                    ]),
                    origin: rt::Origin::new(),
                })
            };
            let row = ProviderModel {
                slug: value.clone(),
                name: name.clone(),
                auto_compact: Some(ProviderModelAutoCompact { key: value.clone(), ..Default::default() }),
                is_default,
                capabilities,
                origin: rt::Origin::ordered(&["slug", "name", "autoCompact", "isDefault", "capabilities"]),
                ..Default::default()
            };
            catalog.insert(value.clone(), row);
        }
    }

    /// Read a session answer's `configOptions`; one without any changes nothing.
    pub fn load(&self, response: &Value) {
        self.read(response.get("configOptions"));
    }

    fn offers(&self, key: &str, value: &str) -> bool {
        self.pickers.borrow().get(key).is_some_and(|picker| picker.choices.iter().any(|row| row.value == value))
    }

    async fn set(&self, peer: &Rc<AcpPeer>, session_id: &str, key: &str, value: &str) -> Result<()> {
        let option = self.pickers.borrow().get(key).map(|option| (option.id.clone(), option.current == value));
        if let Some((_, true)) = option {
            return Ok(());
        }
        // A cold session/resume may omit configOptions. In that case submit the saved value under the documented ACP id for the CLI to validate.
        if !self.pickers.borrow().is_empty() && !self.offers(key, value) {
            return Err(Error::new(format!("The selected Antigravity {key} is unavailable. Refresh models or change the selection.")));
        }
        let before = self.revision.get();
        let config_id = option.map_or_else(|| key.to_owned(), |(id, _)| id);
        let params = json!({ "sessionId": session_id, "configId": config_id, "value": value });
        let response = peer.request("session/set_config_option", Some(params), AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.submit_ms)).await?;
        // A newer config_option_update on the same pipe takes precedence over this response.
        if self.revision.get() == before {
            if let Some(option) = self.pickers.borrow_mut().get_mut(key) {
                option.current = value.to_owned();
            }
            self.read(response.get("configOptions"));
        }
        let pickers = self.pickers.borrow();
        if !pickers.is_empty() && pickers.get(key).is_none_or(|picker| picker.current != value) {
            return Err(Error::new(format!("Antigravity did not apply the requested {key}.")));
        }
        Ok(())
    }

    /// Set the session's model, thinking level and mode to the turn's. `Err` when the CLI does not offer, refuses or does not apply one.
    pub async fn apply(&self, peer: &Rc<AcpPeer>, session_id: &str, selection: &ModelSelection, runtime_mode: RuntimeMode, plan: bool) -> Result<()> {
        if selection.model != DEFAULT_MODEL.slug {
            self.set(peer, session_id, "model", &selection.model).await?;
        }
        let effort = selection.options.iter().flatten().find(|option| option.id == "thought_level").and_then(|option| option.value.as_str());
        if let Some(effort) = effort {
            self.set(peer, session_id, "thought_level", effort).await?;
        }
        let mode = match runtime_mode {
            _ if plan => "plan",
            RuntimeMode::AutoAcceptEdits => "accept-edits",
            RuntimeMode::Auto if self.offers("mode", "auto") => "auto",
            _ => "default",
        };
        self.set(peer, session_id, "mode", mode).await
    }

    /// Select every model once, to read its thinking levels, then the original again. Only on a disposable catalog session, never on a user's
    /// conversation.
    pub async fn discover_levels(&self, peer: &Rc<AcpPeer>, session_id: &str) -> Result<()> {
        let Some(original) = self.model().filter(|model| !model.is_empty()) else { return Ok(()) };
        let discovered = async {
            for model in self.models() {
                if model.slug != original {
                    self.set(peer, session_id, "model", &model.slug).await?;
                }
            }
            Ok(())
        }
        .await;
        self.set(peer, session_id, "model", &original).await?;
        discovered
    }
}
