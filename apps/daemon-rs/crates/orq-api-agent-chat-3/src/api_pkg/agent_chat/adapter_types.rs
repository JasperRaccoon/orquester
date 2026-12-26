//! Port of packages/api/src/agent-chat/adapter-types.ts
//!
//! The adapter-facing contracts (spec §4.1, §4.3, §4.4, §4.6), from T3 Code (MIT): `packages/contracts/src/provider.ts`,
//! `model.ts`, `server.ts` and `apps/server/src/provider/Services/ProviderAdapter.ts`.
//!
//! `@orquester/api` also has a `RuntimeMode` meaning the *client platform*. This one is the *permission* mode; the root
//! barrel re-exports it as [`AgentRuntimeMode`].
//!
//! TS only casts JSON to the types a thread's log, its head, the provider snapshot cache or a host's answer carry: those read
//! a missing or odd field as absent (a required one as empty, `false` or `unknown`) instead of refusing the record around
//! them. What keeps its strictness is a discriminant, and the types only this process makes ([`ProviderSession`],
//! [`AccountHome`], [`ThreadSnapshot`]).

use orq_api_agent_chat_2::api_pkg::agent_chat::runtime_events::ProviderUsageLimits;
use rt::serde_ext::{lenient, lenient_vec};
use serde::de::{DeserializeOwned, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;

/// [`lenient`] for a count: also reads `1.0`; any other shape is `None`.
fn lenient_int_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(rt::serde_ext::int::deserialize(Value::deserialize(d)?).ok())
}

/// [`lenient_int_opt`] for a required count: any other shape is 0.
pub(super) fn lenient_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(lenient_int_opt(d)?.unwrap_or_default())
}

/// `x?: T[]`: entries of the wrong shape are dropped, anything that is no array is absent.
pub(super) fn lenient_list<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<Vec<T>>, D::Error> {
    match Value::deserialize(d)? {
        list @ Value::Array(_) => Ok(lenient_vec(list).ok()),
        _ => Ok(None),
    }
}

/// The one value a discriminant field can have, so a struct keeps `type` where TS declares it among its keys and an
/// untagged union of such structs still decodes by `type`. Filled by `Default`.
macro_rules! literal_type {
    ($(#[$meta:meta])* $name:ident = $text:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            #[default]
            #[serde(rename = $text)]
            Is,
        }
    };
}

rt::string_enum! {
    /// The provider adapters. One this build does not know (a newer host's thread or snapshot, after a rollback) is kept as it
    /// came: its thread is read like any other, and no adapter runs it.
    pub enum AgentAdapterId {
        Claude = "claude",
        Codex = "codex",
        Opencode = "opencode",
        Grok = "grok",
        Antigravity = "antigravity",
        ..Unknown
    }
}

// --- Modes (§4.4) ---

/// Permission mode, expressed as launch configuration by every provider, which is why changing it restarts the
/// session (§3.4). A mode this build does not know (a newer host's) is kept as it came; it ranks as the narrowest caller
/// and the widest target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuntimeMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    FullAccess,
    /// Any other spelling, as read. One copy per spelling lives as long as the process.
    Other(&'static str),
}

impl RuntimeMode {
    /// Every known mode, narrowest first.
    pub const ALL: &'static [Self] = &[Self::ApprovalRequired, Self::AutoAcceptEdits, Self::Auto, Self::FullAccess];
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ApprovalRequired => "approval-required",
            Self::AutoAcceptEdits => "auto-accept-edits",
            Self::Auto => "auto",
            Self::FullAccess => "full-access",
            Self::Other(mode) => mode,
        }
    }
    /// The known mode spelled exactly `name`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|mode| mode.as_str() == name)
    }
}

impl From<&str> for RuntimeMode {
    /// The mode spelled `name`, known or not: TS only casts what a host says.
    fn from(name: &str) -> Self {
        static OTHERS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        Self::from_name(name).unwrap_or_else(|| {
            let mut others = OTHERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            Self::Other(others.iter().copied().find(|known| *known == name).unwrap_or_else(|| {
                let kept: &'static str = Box::leak(name.into());
                others.push(kept);
                kept
            }))
        })
    }
}

impl std::fmt::Display for RuntimeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for RuntimeMode {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RuntimeMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(String::deserialize(d)?.as_str().into())
    }
}

/// Alias under which the root `@orquester/api` barrel exports [`RuntimeMode`].
pub type AgentRuntimeMode = RuntimeMode;

/// Every mode, narrowest first: its index is its breadth.
pub const RUNTIME_MODES: &[RuntimeMode] = RuntimeMode::ALL;

/// §4.4. `full-access` is what every terminal launcher in the catalog always did (`--dangerously-skip-permissions`,
/// `--yolo`): a chat tab must not be more restrictive than the tab it replaced.
pub const DEFAULT_RUNTIME_MODE: RuntimeMode = RuntimeMode::FullAccess;

/// Ask before authorizing Antigravity tools unless the user chooses another mode.
pub fn default_runtime_mode_for(ref_id: &str) -> RuntimeMode {
    if ref_id == "agy" { RuntimeMode::ApprovalRequired } else { DEFAULT_RUNTIME_MODE }
}

pub const ANTIGRAVITY_ACP_ARGS: [&str; 3] = ["acp", "--gemini-dir", ".gemini-orquester"];
/// `agy`, [`ANTIGRAVITY_ACP_ARGS`] and `--login`.
pub const ANTIGRAVITY_LOGIN: &str = "agy acp --gemini-dir .gemini-orquester --login";

rt::string_enum! {
    /// Plan mode is a PER-TURN field and never restarts anything (§3.4). It is client-local per thread (§6.2) and re-sent
    /// with every `/turn`.
    pub enum InteractionMode {
        Default = "default",
        Plan = "plan",
        ..Unknown
    }
}

pub const DEFAULT_INTERACTION_MODE: InteractionMode = InteractionMode::Default;

// --- Model selection (§4.1) ---

/// One choice of a select option.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderOptionChoice {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderOptionChoice);

literal_type! {
    /// `"select"`.
    SelectType = "select"
}
literal_type! {
    /// `"boolean"`.
    BooleanType = "boolean"
}

/// An option picked from a list. `r#type` comes from `..Default::default()`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SelectProviderOptionDescriptor {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub r#type: SelectType,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub options: Vec<ProviderOptionChoice>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(SelectProviderOptionDescriptor);

/// An option that is on or off. `r#type` comes from `..Default::default()`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct BooleanProviderOptionDescriptor {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub r#type: BooleanType,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub current_value: Option<bool>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(BooleanProviderOptionDescriptor);

rt::string_enum! {
    /// `ProviderOptionDescriptor["type"]`.
    pub enum ProviderOptionType {
        Select = "select",
        Boolean = "boolean",
    }
}

/// The model-selection options schema (§4.1), told apart by `type`. Descriptor ids in use: Claude `effort`, `thinking`,
/// `fastMode`; Codex `effort` (a plain string, not an enum) and `serviceTier`; OpenCode `variant` (labelled "Reasoning")
/// and `agent`; Grok `reasoningEffort`, carried as ACP `_meta`; Antigravity `thought_level`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderOptionDescriptor {
    Select(SelectProviderOptionDescriptor),
    Boolean(BooleanProviderOptionDescriptor),
}

impl ProviderOptionDescriptor {
    pub fn id(&self) -> &str {
        match self {
            Self::Select(d) => &d.id,
            Self::Boolean(d) => &d.id,
        }
    }
    pub fn label(&self) -> &str {
        match self {
            Self::Select(d) => &d.label,
            Self::Boolean(d) => &d.label,
        }
    }
    pub fn description(&self) -> Option<&str> {
        match self {
            Self::Select(d) => d.description.as_deref(),
            Self::Boolean(d) => d.description.as_deref(),
        }
    }
    pub const fn option_type(&self) -> ProviderOptionType {
        match self {
            Self::Select(_) => ProviderOptionType::Select,
            Self::Boolean(_) => ProviderOptionType::Boolean,
        }
    }
    pub const fn as_select(&self) -> Option<&SelectProviderOptionDescriptor> {
        match self {
            Self::Select(d) => Some(d),
            Self::Boolean(_) => None,
        }
    }
    pub const fn as_boolean(&self) -> Option<&BooleanProviderOptionDescriptor> {
        match self {
            Self::Boolean(d) => Some(d),
            Self::Select(_) => None,
        }
    }
}

impl From<SelectProviderOptionDescriptor> for ProviderOptionDescriptor {
    fn from(descriptor: SelectProviderOptionDescriptor) -> Self {
        Self::Select(descriptor)
    }
}

impl From<BooleanProviderOptionDescriptor> for ProviderOptionDescriptor {
    fn from(descriptor: BooleanProviderOptionDescriptor) -> Self {
        Self::Boolean(descriptor)
    }
}

/// `string | boolean`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ProviderOptionSelectionValue {
    String(String),
    Boolean(bool),
}

impl ProviderOptionSelectionValue {
    /// The string, or `None` for a boolean (`typeof value === "string"`).
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            Self::Boolean(_) => None,
        }
    }
    /// The boolean, or `None` for a string.
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Boolean(value) => Some(*value),
            Self::String(_) => None,
        }
    }
}

impl From<&str> for ProviderOptionSelectionValue {
    fn from(value: &str) -> Self {
        Self::String(value.to_owned())
    }
}

impl From<String> for ProviderOptionSelectionValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

impl From<bool> for ProviderOptionSelectionValue {
    fn from(value: bool) -> Self {
        Self::Boolean(value)
    }
}

/// The value picked for one option.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderOptionSelection {
    pub id: String,
    pub value: ProviderOptionSelectionValue,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderOptionSelection);

/// What a model lets the user choose.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ModelCapabilities {
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub option_descriptors: Option<Vec<ProviderOptionDescriptor>>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ModelCapabilities);

/// What a thread is pinned to (§4.1). A **deep-equality** change of this whole object restarts a Claude session (§3.4);
/// other adapters apply it live.
///
/// `instance_id` is the routing key: the registry `refId` plus the account that owns the session. It is optional so a bare
/// model slug still decodes.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ModelSelection {
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub model: String,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ProviderOptionSelection>>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ModelSelection);

// --- Attachments (§4.1 input bounds: stated once, referenced everywhere) ---

/// `input` is one flat string, trimmed, at most this many characters (UTF-16 units).
pub const MAX_TURN_INPUT_CHARS: usize = 120_000;
/// Bound the number of uploaded references per turn or question. Adapters decide which to inline.
pub const MAX_TURN_ATTACHMENTS: usize = 100;
/// Images must match `^image/` and be ≤ 10 MiB.
pub const MAX_TURN_IMAGE_BYTES: i64 = 10 * 1024 * 1024;
/// Files ≤ 50 MiB.
pub const MAX_TURN_FILE_BYTES: i64 = 50 * 1024 * 1024;

rt::string_enum! {
    /// One of [`SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES`].
    pub enum SupportedAttachmentImageMimeType {
        Gif = "image/gif",
        Jpeg = "image/jpeg",
        Png = "image/png",
        Webp = "image/webp",
    }
}

/// gif/jpeg/png/webp only (§4.1).
pub const SUPPORTED_ATTACHMENT_IMAGE_MIME_TYPES: [&str; 4] = ["image/gif", "image/jpeg", "image/png", "image/webp"];

literal_type! {
    /// `"image"`.
    ImageType = "image"
}
literal_type! {
    /// `"file"`.
    FileType = "file"
}

/// An image upload. `r#type` comes from `..Default::default()`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ImageAttachmentRef {
    pub r#type: ImageType,
    pub id: String,
    pub name: String,
    pub mime_type: String,
    #[serde(with = "rt::serde_ext::int")]
    pub size_bytes: i64,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ImageAttachmentRef);

/// Any other upload. `r#type` comes from `..Default::default()`.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct FileAttachmentRef {
    pub r#type: FileType,
    pub id: String,
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    pub size_bytes: i64,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(FileAttachmentRef);

fn unknown_type() -> String {
    "unknown".to_owned()
}

fn read_unknown_type<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(lenient::<D, Option<String>>(d)?.unwrap_or_else(unknown_type))
}

/// The catch-all arm of [`AttachmentRef`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct UnknownAttachmentRef {
    /// `"unknown"` as this build writes it; a newer producer's own type is kept as spelled.
    #[serde(default = "unknown_type", deserialize_with = "read_unknown_type")]
    pub r#type: String,
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(UnknownAttachmentRef);

/// References only: never bytes and never a data URL (§6.3). Resolved by the host against the thread's `attachments/`
/// dir. The third arm is a deliberate forward-compat catch-all so a newer producer cannot break an older decoder: every
/// `type` but `image` and `file` decodes to it, and so does an `image` or a `file` that misses a field its arm must have, with
/// its `type` as spelled: ask [`AttachmentRef::attachment_type`] for `attachment.type === "image"`.
///
/// `path` is the attachment's absolute path on the host, answered by the **upload** so the composer can name the file in
/// the prompt (§7.4). It is a courtesy of that one reply and nothing more: the host's command validation rebuilds every
/// ref from `{type, id, name, mimeType, sizeBytes}`, so no command body reaches an adapter with it and no event ever
/// carries it. An older host answers without it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttachmentRef {
    Image(ImageAttachmentRef),
    File(FileAttachmentRef),
    Unknown(UnknownAttachmentRef),
}

impl AttachmentRef {
    /// `{ type: "image", … }` without a `path`.
    pub fn image(id: impl Into<String>, name: impl Into<String>, mime_type: impl Into<String>, size_bytes: i64) -> Self {
        Self::Image(ImageAttachmentRef {
            r#type: ImageType::Is,
            id: id.into(),
            name: name.into(),
            mime_type: mime_type.into(),
            size_bytes,
            path: None,
            origin: rt::Origin::new(),
        })
    }
    /// `{ type: "file", … }` without a `path`.
    pub fn file(id: impl Into<String>, name: impl Into<String>, mime_type: Option<String>, size_bytes: i64) -> Self {
        Self::File(FileAttachmentRef { r#type: FileType::Is, id: id.into(), name: name.into(), mime_type, size_bytes, path: None, origin: rt::Origin::new() })
    }
    /// `{ type: "unknown", … }`.
    pub fn unknown(id: impl Into<String>, name: impl Into<String>, mime_type: Option<String>, size_bytes: Option<i64>) -> Self {
        Self::Unknown(UnknownAttachmentRef { r#type: unknown_type(), id: id.into(), name: name.into(), mime_type, size_bytes, origin: rt::Origin::new() })
    }
    /// The `type` literal.
    pub fn attachment_type(&self) -> &str {
        match self {
            Self::Image(_) => "image",
            Self::File(_) => "file",
            Self::Unknown(a) => &a.r#type,
        }
    }
    pub fn id(&self) -> &str {
        match self {
            Self::Image(a) => &a.id,
            Self::File(a) => &a.id,
            Self::Unknown(a) => &a.id,
        }
    }
    pub fn name(&self) -> &str {
        match self {
            Self::Image(a) => &a.name,
            Self::File(a) => &a.name,
            Self::Unknown(a) => &a.name,
        }
    }
    pub fn mime_type(&self) -> Option<&str> {
        match self {
            Self::Image(a) => Some(&a.mime_type),
            Self::File(a) => a.mime_type.as_deref(),
            Self::Unknown(a) => a.mime_type.as_deref(),
        }
    }
    pub const fn size_bytes(&self) -> Option<i64> {
        match self {
            Self::Image(a) => Some(a.size_bytes),
            Self::File(a) => Some(a.size_bytes),
            Self::Unknown(a) => a.size_bytes,
        }
    }
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Image(a) => a.path.as_deref(),
            Self::File(a) => a.path.as_deref(),
            Self::Unknown(_) => None,
        }
    }
    pub const fn as_image(&self) -> Option<&ImageAttachmentRef> {
        match self {
            Self::Image(a) => Some(a),
            _ => None,
        }
    }
}

/// The composer-chip record set persisted beside a user message for re-render only (§4.1). `@file` references are
/// flattened into `input`; this binds attachments by id and never holds bytes.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ComposerContextRecord {
    /// `file`, `attachment`, `selection`, `element`, or any other string.
    #[serde(default, deserialize_with = "lenient")]
    pub kind: String,
    #[serde(default, deserialize_with = "lenient")]
    pub label: String,
    /// Absolute path for a file chip; attachment id for an attachment chip.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ComposerContextRecord);

// --- Account homes (§3.1, §5.1, §5.2) ---

rt::string_enum! {
    /// Which home dir a thread's provider child runs under. Mirrors `AgentConversationHome` in the resume picker (§5.3).
    pub enum AccountHomeKind {
        System = "system",
        Account = "account",
        ..Unknown
    }
}

/// Resolved account home handed to `start_session` (§4.1).
///
/// §5.2's persisted `chat.home` is only the [`AccountHomeKind`]; `path` lives on this runtime shape and is **host-side
/// only**, never put on the wire. It is already absolute because nothing expands `~` for a child (§3.1).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountHome {
    pub kind: AccountHomeKind,
    /// Managed agent-account id: set only when `kind` is `Account`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// Absolute path of the home dir. Host-side only.
    pub path: String,
}

// --- Sessions (§4.1) ---

rt::string_enum! {
    /// The five states `session.state.changed` carries. `idle` exists only on the thread head (§5.1), for a thread that
    /// has no session yet.
    pub enum ProviderSessionStatus {
        Starting = "starting",
        Ready = "ready",
        Running = "running",
        Stopped = "stopped",
        Error = "error",
    }
}

/// The whole session record `start_session` returns, not just a cursor (§4.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderSession {
    pub thread_id: String,
    pub status: ProviderSessionStatus,
    pub runtime_mode: RuntimeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Adapter-owned resume blob: `unknown` by contract, and the only thing persisted for resume. Codex `{threadId}`;
    /// OpenCode and Grok `{schemaVersion: 1, sessionId}`; Claude `{threadId, resume, resumeSessionAt, turnCount,
    /// turnStartMessageIds[]}`. A cursor that fails its own shape check means "no resume", never an error.
    /// `None` is absent, `Some(Value::Null)` an explicit null.
    #[serde(default, deserialize_with = "rt::serde_ext::present", skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// One turn of a [`ThreadSnapshot`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderThreadTurnSnapshot {
    pub id: String,
    /// Opaque provider items.
    pub items: Vec<Value>,
}

/// Used to reconcile after a restart without replaying a transcript into the provider (§4.1). Not to be confused with
/// `thread`'s `ThreadSnapshotPayload`, the §6.3 read.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSnapshot {
    pub thread_id: String,
    pub turns: Vec<ProviderThreadTurnSnapshot>,
}

// --- Capabilities (§4.1) ---

/// How the host runs manual context compaction for an adapter (§4.1). Native adapters (Codex, OpenCode) expose a start
/// call and must emit a compacted thread state when they finish; slash-command adapters (Claude, Grok) get the command
/// sent as an ordinary turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ProviderCompaction {
    Native,
    /// `command` starts with `/`.
    SlashCommand { command: Cow<'static, str> },
}

rt::string_enum! {
    /// A goal-chip action (goals §4.5, §8.2).
    pub enum GoalAction {
        Continue = "continue",
        Pause = "pause",
        Resume = "resume",
        Clear = "clear",
    }
}

rt::string_enum! {
    /// Who parses `/goal …` ([`AdapterGoalSupport::command`]).
    pub enum AdapterGoalCommand {
        /// Forwarded verbatim (Claude, Grok).
        Provider = "provider",
        /// The host parses it (Codex).
        Host = "host",
    }
}

/// How an adapter surfaces its provider's goal (goals §4.5). Claude `{provider, [continue, clear], false}`; Codex
/// `{host, [pause, resume, clear], true}`; Grok `{provider, [resume, clear], false}`.
/// Reading one is [`parse_goal_support`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterGoalSupport {
    pub command: AdapterGoalCommand,
    /// Chip actions this provider honours (goals §8.2).
    pub actions: Cow<'static, [GoalAction]>,
    /// The provider starts turns by itself while a goal is active (Codex).
    pub continues_across_turns: bool,
}

impl<'de> Deserialize<'de> for AdapterGoalSupport {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        parse_goal_support(&Value::deserialize(d)?).ok_or_else(|| serde::de::Error::custom("not a goal support block"))
    }
}

/// Every [`GoalAction`], in the spec's order: what [`parse_goal_support`] keeps.
pub const GOAL_ACTIONS: &[GoalAction] = GoalAction::ALL;

/// `capabilities.goals` read field-wise (goals §4.5; §9's additive rule, from the reading side): `None` when it is absent
/// or does not read (a provider row from an older host, or a mistyped one), else the block with only the actions this
/// build knows. A snapshot is not trusted input just because our own host sent it: a surviving host runs older code.
/// For TS's `undefined` pass `Value::Null`: the same answer.
pub fn parse_goal_support(value: &Value) -> Option<AdapterGoalSupport> {
    let value = rt::json::record(Some(value))?;
    let command = AdapterGoalCommand::from_name(value.get("command")?.as_str()?)?;
    let actions = value.get("actions")?.as_array()?;
    let continues_across_turns = value.get("continuesAcrossTurns")?.as_bool()?;
    let known = |action: &GoalAction| actions.iter().any(|value| value.as_str() == Some(action.as_str()));
    Some(AdapterGoalSupport {
        command,
        actions: GOAL_ACTIONS.iter().copied().filter(known).collect(),
        continues_across_turns,
    })
}

rt::string_enum! {
    /// Whether a live session can change its model.
    #[derive(Default)]
    pub enum SessionModelSwitch {
        InSession = "in-session",
        #[default]
        Unsupported = "unsupported",
    }
}

/// What an adapter can do (§4.1). Every absent flag means `false`, so an older host's row never offers what it would 404.
/// `compaction` alone must read: there is no safe guess, and the host serves a cached row with its adapter's current block.
/// Constants spell every field out; [`AdapterCapabilities::new`] sets the required ones.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct AdapterCapabilities {
    #[serde(default, deserialize_with = "lenient")]
    pub session_model_switch: SessionModelSwitch,
    /// Codex. Starts a resumed turn with no synthetic user prompt (§3.3).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub promptless_turn_continuation: Option<bool>,
    /// Absent means FALSE: "rewind to here" is withheld. Every adapter declares it; Grok's is false (§5.5 step 2 refuses
    /// before any write). The host's own refusal, `assertRollbackSupported`, goes by adapter id, not this flag.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub supports_conversation_rollback: Option<bool>,
    /// The provider can resume a conversation that is already open elsewhere by **forking** it (Claude's `forkSession`),
    /// so two tabs never advance one cursor. Absent means it cannot: §6.1 then refuses the resume rather than silently
    /// opening a fresh thread the user believes is their old one.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub supports_session_fork: Option<bool>,
    /// Gates the composer chip (§7.4).
    #[serde(default, deserialize_with = "lenient")]
    pub show_plan_mode_toggle: bool,
    /// Lets the status line reserve the meter's space before the first `thread.token-usage.updated` (§7.6).
    #[serde(default, deserialize_with = "lenient")]
    pub reports_context_window: bool,
    pub compaction: ProviderCompaction,
    /// The provider can move a running tool call to the background on the user's request (the `/background` command:
    /// Ctrl+B in the Claude terminal, the SDK's `backgroundTasks` control).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub supports_background_tasks: Option<bool>,
    /// The provider can stop ONE live background task (a workflow run, a subagent, a background shell) and leave the rest
    /// running (the `/task/stop` command; Claude's `stop_task` control). Absent: the liveness banner's Stop, the whole
    /// fleet, is the only one.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub supports_task_stop: Option<bool>,
    /// A subagent's approval takes the user's own words as its denial (Claude's deny `message`, OpenCode's reject
    /// `message`), so a message sent over it (a redirect, `TurnCommandBody.declineApprovals`) goes to the subagent that
    /// asked rather than being steered into the main agent, which never sees the subagent's question. Absent for Codex
    /// and Grok: their approval replies carry no text.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub approval_feedback_to_subagents: Option<bool>,
    /// When a background task the parent launched ends while no turn runs, the provider starts a turn BY ITSELF to hand
    /// the agent its result (Claude, Grok, OpenCode). The host then holds such a completion as a pending wake
    /// (`ThreadHead.pendingWake`) until a turn starts. Absent for Codex: a collab child's result is read by the parent
    /// inside its own turn.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub wakes_on_background_completion: Option<bool>,
    /// A background shell or monitor the agent started outlives every end of its session the user did not ask for (a host
    /// stop, a restart, a crash): the CLI runs it in a process session of its own, which neither the CLI's exit nor the
    /// host lifeline's group kill reaches, and its closing row says so (`leftRunning`). Only the user's end of the session
    /// stops it (Grok). A restart therefore never counts such work as stopped: it is not named to the agent as something
    /// to restart, and alone it never wakes the agent (host updates spec 2026-11-01 R2, R3). Absent: an end of the session
    /// ends its background shells too.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub background_shells_outlive_session: Option<bool>,
    /// The provider's goal surface (goals §4.5). Absent means none: no chip, no tab marker, no goal state (OpenCode).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub goals: Option<AdapterGoalSupport>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(AdapterCapabilities);

impl AdapterCapabilities {
    /// The required fields, every optional one absent.
    pub const fn new(
        session_model_switch: SessionModelSwitch,
        show_plan_mode_toggle: bool,
        reports_context_window: bool,
        compaction: ProviderCompaction,
    ) -> Self {
        AdapterCapabilities {
            session_model_switch,
            promptless_turn_continuation: None,
            supports_conversation_rollback: None,
            supports_session_fork: None,
            show_plan_mode_toggle,
            reports_context_window,
            compaction,
            supports_background_tasks: None,
            supports_task_stop: None,
            approval_feedback_to_subagents: None,
            wakes_on_background_completion: None,
            background_shells_outlive_session: None,
            goals: None,
            origin: rt::Origin::new(),
        }
    }
}

// --- Provider snapshot (§4.1, §4.6.1, §6.3) ---

rt::string_enum! {
    /// [`ProviderAuth::status`].
    #[derive(Default)]
    pub enum ProviderAuthStatus {
        Authenticated = "authenticated",
        Unauthenticated = "unauthenticated",
        #[default]
        Unknown = "unknown",
    }
}

/// Never a credential (§6.3).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderAuth {
    #[serde(default, deserialize_with = "lenient")]
    pub status: ProviderAuthStatus,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub r#type: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderAuth);

impl ProviderAuth {
    /// `{ status }`.
    pub const fn new(status: ProviderAuthStatus) -> Self {
        ProviderAuth { status, r#type: None, label: None, email: None, origin: rt::Origin::new() }
    }
}

/// [`ProviderModel::auto_compact`].
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderModelAutoCompact {
    /// The id the limit is stored under: two rows that run the same model share it.
    #[serde(default, deserialize_with = "lenient")]
    pub key: String,
    /// The most tokens the CLI lets the model fill, when the catalogue says.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    /// What the CLI uses by itself, when the catalogue says.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub default_tokens: Option<i64>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderModelAutoCompact);

/// One model of a provider's catalogue.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderModel {
    #[serde(default, deserialize_with = "lenient")]
    pub slug: String,
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub is_legacy: Option<bool>,
    /// The model's context window in tokens, when the provider's catalogue states one (OpenCode's `limit.context`, Grok's
    /// `totalContextTokens`). Absent means unknown; a handoff into the model then assumes
    /// `HANDOFF_FALLBACK_CONTEXT_WINDOW`.
    #[serde(default, deserialize_with = "lenient_int_opt", skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    /// Set when this model's autocompact limit can be chosen (`AgentPrefs.autoCompactLimits`).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub auto_compact: Option<ProviderModelAutoCompact>,
    /// `null` when the model has none.
    #[serde(default, deserialize_with = "lenient")]
    pub capabilities: Option<ModelCapabilities>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderModel);

/// The only argument metadata that exists (§4.6.1).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SlashCommandInput {
    #[serde(default, deserialize_with = "lenient")]
    pub hint: String,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(SlashCommandInput);

/// One entry of the `/` menu (§4.6.1).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SlashCommand {
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub input: Option<SlashCommandInput>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(SlashCommand);

/// [`Skill::scope`]: open, so a provider's own scope is kept as spelled.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SkillScope {
    User,
    Project,
    Plugin,
    Bundled,
    Other(String),
}

impl SkillScope {
    /// The wire spelling.
    pub fn as_str(&self) -> &str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Plugin => "plugin",
            Self::Bundled => "bundled",
            Self::Other(scope) => scope,
        }
    }
}

impl From<&str> for SkillScope {
    fn from(scope: &str) -> Self {
        match scope {
            "user" => Self::User,
            "project" => Self::Project,
            "plugin" => Self::Plugin,
            "bundled" => Self::Bundled,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl std::fmt::Display for SkillScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for SkillScope {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SkillScope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::from(String::deserialize(deserializer)?.as_str()))
    }
}

/// §4.6.1 / §4.6.8. The last two flags are inverse: `user_invocation_only` means the composer MUST offer it under `/` (the
/// agent cannot start it); `user_invocable: Some(false)` means it must NOT.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct Skill {
    #[serde(default, deserialize_with = "lenient")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient")]
    pub path: String,
    #[serde(default, deserialize_with = "lenient")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub scope: Option<SkillScope>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub user_invocation_only: Option<bool>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub user_invocable: Option<bool>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(Skill);

/// Per-cwd overlay of the machine-level catalog (§4.6.4). A cwd is probed once, at most 16 are retained per provider, and
/// a probe that comes back empty never blanks a non-empty cached list.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct WorkspaceSnapshot {
    #[serde(default, deserialize_with = "lenient")]
    pub cwd: String,
    #[serde(default, deserialize_with = "lenient")]
    pub checked_at: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub slash_commands: Vec<SlashCommand>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub skills: Vec<Skill>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(WorkspaceSnapshot);

rt::string_enum! {
    /// [`ProviderVersionAdvisory::status`].
    #[derive(Default)]
    pub enum ProviderVersionAdvisoryStatus {
        #[default]
        Unknown = "unknown",
        Current = "current",
        BehindLatest = "behind_latest",
    }
}

/// Whether the installed CLI is behind its latest release. Every `None` is written as `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderVersionAdvisory {
    #[serde(default, deserialize_with = "lenient")]
    pub status: ProviderVersionAdvisoryStatus,
    #[serde(default, deserialize_with = "lenient")]
    pub current_version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub latest_version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub update_command: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub can_update: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub checked_at: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub message: Option<String>,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderVersionAdvisory);

rt::string_enum! {
    /// [`ProviderSnapshot::status`].
    #[derive(Default)]
    pub enum ProviderSnapshotStatus {
        Ready = "ready",
        Degraded = "degraded",
        Error = "error",
        #[default]
        Unknown = "unknown",
    }
}

/// One adapter's snapshot, produced by one `refresh()` call, never two (§4.1). Probes never authenticate and never open a
/// real session (§6.3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ProviderSnapshot {
    /// Adapter id.
    pub id: AgentAdapterId,
    /// Registry ids served by this adapter.
    #[serde(default, deserialize_with = "lenient_vec")]
    pub ref_ids: Vec<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub installed: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub status: ProviderSnapshotStatus,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub auth: ProviderAuth,
    #[serde(default, deserialize_with = "lenient")]
    pub checked_at: String,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub models: Vec<ProviderModel>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub slash_commands: Vec<SlashCommand>,
    /// Per-provider empty-state copy for the `/` menu, when an empty `slash_commands` is a **known gap** rather than a
    /// failed probe: Codex has no command-catalog RPC at all (§4.6.2). Absent means the generic empty state.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub command_catalog_note: Option<String>,
    #[serde(default, deserialize_with = "lenient_vec")]
    pub skills: Vec<Skill>,
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub workspace_snapshots: Option<Vec<WorkspaceSnapshot>>,
    /// Absent when the adapter has no notion of subscription usage.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub usage_limits: Option<ProviderUsageLimits>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub version_advisory: Option<ProviderVersionAdvisory>,
    /// The client cannot render without this (§6.3): plan-mode chip, "rewind to here", the meter's space.
    pub capabilities: AdapterCapabilities,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ProviderSnapshot);

#[cfg(test)]
#[path = "adapter_types_test.rs"]
mod adapter_types_test;
