//! Port of apps/daemon/src/session-profiles/manifest.ts
//!
//! Agent Profiles, a prepared directory's `manifest.json`: the contract between the daemon's preparation (which writes it LAST into the
//! staging directory, before it is published) and the agent host's adapters (which read it from `HostThreadProfile.preparedDir` at every
//! launch).
//!
//! ```text
//! { schema: 1, profileId, revision, agent, accountKey, preparedAt, fingerprint?, agentSection }
//! ```
//!
//! The envelope is shared; `agentSection` is per agent (`manifest/<agent>.rs` of orq-session-profiles-1, each owned by that agent's
//! preparer). A launch whose manifest is missing, does not read, or names another profile, revision or agent FAILS with the reason: it never
//! falls back to Global (spec §2 anti-goals).
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_session_profiles_1::session_profiles::manifest::claude::{CLAUDE_PREPARED_SECTION_SCHEMA, ClaudePreparedSection};
use orq_session_profiles_1::session_profiles::manifest::codex::{CODEX_PREPARED_SECTION_SCHEMA, CodexPreparedSection};
use orq_session_profiles_1::session_profiles::manifest::grok::{GROK_PREPARED_SECTION_SCHEMA, GrokPreparedSection};
use orq_session_profiles_1::session_profiles::manifest::opencode::{OPENCODE_PREPARED_SECTION_SCHEMA, OpenCodePreparedSection};
use rt::ErrorClass;
use rt::crypto::random_uuid;
use rt::fs::{self, RmOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::borrow::Cow;
use zod::{Schema, z};

/// The `agent-section` schemas and types of each agent (TS `manifest/*.ts`).
pub use orq_session_profiles_1::session_profiles::manifest::{claude, codex, grok, opencode};

pub const PREPARED_MANIFEST_FILE: &str = "manifest.json";
const PREPARED_MANIFEST_SCHEMA: i64 = 1;

fn manifest_schema(agent: SessionProfileAgentId, section: Schema) -> Schema {
    z::object([
        ("schema", z::literal(PREPARED_MANIFEST_SCHEMA)),
        ("profileId", z::string().min(1)),
        ("revision", z::string().min(1)),
        ("accountKey", z::string().min(1)),
        ("preparedAt", z::string()),
        ("fingerprint", z::string().optional()),
        ("agent", z::literal(agent.as_str())),
        ("agentSection", section),
    ])
    .passthrough()
}

zod::schema! {
    static PREPARED_MANIFEST_SCHEMAS = z::discriminated_union("agent", [
        manifest_schema(SessionProfileAgentId::Claude, CLAUDE_PREPARED_SECTION_SCHEMA.clone()),
        manifest_schema(SessionProfileAgentId::Codex, CODEX_PREPARED_SECTION_SCHEMA.clone()),
        manifest_schema(SessionProfileAgentId::Grok, GROK_PREPARED_SECTION_SCHEMA.clone()),
        manifest_schema(SessionProfileAgentId::Opencode, OPENCODE_PREPARED_SECTION_SCHEMA.clone()),
    ]);
}

/// The `agentSection` of whichever agent the manifest is for: the variant IS the manifest's `agent`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PreparedSections {
    Claude(ClaudePreparedSection),
    Codex(CodexPreparedSection),
    Grok(GrokPreparedSection),
    Opencode(OpenCodePreparedSection),
}
impl PreparedSections {
    /// The agent the section is for.
    pub fn agent(&self) -> SessionProfileAgentId {
        match self {
            Self::Claude(_) => SessionProfileAgentId::Claude,
            Self::Codex(_) => SessionProfileAgentId::Codex,
            Self::Grok(_) => SessionProfileAgentId::Grok,
            Self::Opencode(_) => SessionProfileAgentId::Opencode,
        }
    }
}

/// One agent's section type: what code that knows its agent is generic over (TS `PreparedSectionFor<A>`).
/// `ClaudePreparedSection::from_sections(preparer.prepare(&ctx).await?)` narrows; `section.into()` widens.
pub trait PreparedSectionFor: Clone + std::fmt::Debug + PartialEq + Serialize + Into<PreparedSections> + 'static {
    /// The agent (TS `A`).
    const AGENT: SessionProfileAgentId;
    /// The section when it is this agent's.
    fn from_sections(section: PreparedSections) -> Option<Self>;
}
macro_rules! section_of {
    ($($section:ident => $agent:ident),*) => {$(
        impl From<$section> for PreparedSections {
            fn from(section: $section) -> Self {
                Self::$agent(section)
            }
        }
        impl PreparedSectionFor for $section {
            const AGENT: SessionProfileAgentId = SessionProfileAgentId::$agent;
            fn from_sections(section: PreparedSections) -> Option<Self> {
                match section {
                    PreparedSections::$agent(section) => Some(section),
                    _ => None,
                }
            }
        }
    )*};
}
section_of!(ClaudePreparedSection => Claude, CodexPreparedSection => Codex, GrokPreparedSection => Grok, OpenCodePreparedSection => Opencode);

/// A manifest whose `agentSection` is `S`: one agent's section ([`read_prepared_manifest`]) or, as [`PreparedManifest`], any. TS's `schema: 1`
/// and `agent` are not fields: they follow from the type and are written out in their place.
#[derive(Clone, Debug, PartialEq)]
pub struct PreparedManifestFor<S> {
    pub profile_id: String,
    /// The profile revision this directory was prepared from.
    pub revision: String,
    /// `session_profile_account_key(account_id)` or `SESSION_PROFILE_SHARED_ACCOUNT_KEY` (orq-config-3).
    pub account_key: String,
    /// ISO time the preparation finished.
    pub prepared_at: String,
    /// The preparation lifecycle's staleness key (`lifecycle.rs`): an opaque hash of the revision, the preparer's version, the agent CLI's
    /// version and the Global inputs the preparer read. Optional so a manifest without it still reads (it is then simply stale).
    pub fingerprint: Option<String>,
    pub agent_section: S,
    /// Keys this build does not know.
    pub extra: Map<String, Value>,
}

/// A manifest of any agent.
pub type PreparedManifest = PreparedManifestFor<PreparedSections>;

impl PreparedManifest {
    /// `manifest.agent`.
    pub fn agent(&self) -> SessionProfileAgentId {
        self.agent_section.agent()
    }
}
impl<S: PreparedSectionFor> From<PreparedManifestFor<S>> for PreparedManifest {
    fn from(manifest: PreparedManifestFor<S>) -> Self {
        let PreparedManifestFor { profile_id, revision, account_key, prepared_at, fingerprint, agent_section, extra } = manifest;
        Self { profile_id, revision, account_key, prepared_at, fingerprint, agent_section: agent_section.into(), extra }
    }
}
impl Serialize for PreparedManifest {
    fn serialize<T: Serializer>(&self, serializer: T) -> Result<T::Ok, T::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("schema", &PREPARED_MANIFEST_SCHEMA)?;
        map.serialize_entry("profileId", &self.profile_id)?;
        map.serialize_entry("revision", &self.revision)?;
        map.serialize_entry("agent", &self.agent())?;
        map.serialize_entry("accountKey", &self.account_key)?;
        map.serialize_entry("preparedAt", &self.prepared_at)?;
        if let Some(fingerprint) = &self.fingerprint {
            map.serialize_entry("fingerprint", fingerprint)?;
        }
        map.serialize_entry("agentSection", &self.agent_section)?;
        for (key, value) in &self.extra {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// Why a prepared directory cannot be launched from. The message is safe to show the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedManifestError {
    pub message: String,
}
impl PreparedManifestError {
    /// `new PreparedManifestError(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for PreparedManifestError {
    fn name(&self) -> Cow<'static, str> {
        "PreparedManifestError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// Parses a manifest value; fails with a [`PreparedManifestError`].
pub fn parse_prepared_manifest(value: &Value) -> Result<PreparedManifest, PreparedManifestError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Envelope {
        #[serde(rename = "schema")]
        _schema: Value,
        profile_id: String,
        revision: String,
        agent: SessionProfileAgentId,
        account_key: String,
        prepared_at: String,
        fingerprint: Option<String>,
        agent_section: Value,
        #[serde(flatten)]
        extra: Map<String, Value>,
    }
    let unreadable = |detail: String| PreparedManifestError::new(format!("The prepared profile's manifest does not read{detail}."));
    let parsed = PREPARED_MANIFEST_SCHEMAS.safe_parse(value).map_err(|error| {
        unreadable(error.issues.first().map_or_else(String::new, |issue| {
            let path = issue.path_join(".");
            format!(" ({}: {})", if path.is_empty() { "root" } else { &path }, issue.message)
        }))
    })?;
    let misread = |error: serde_json::Error| unreadable(format!(" (root: {error})"));
    let Envelope { _schema, profile_id, revision, agent, account_key, prepared_at, fingerprint, agent_section, extra } =
        serde_json::from_value(parsed).map_err(misread)?;
    let agent_section = match agent {
        SessionProfileAgentId::Claude => serde_json::from_value(agent_section).map(PreparedSections::Claude),
        SessionProfileAgentId::Codex => serde_json::from_value(agent_section).map(PreparedSections::Codex),
        SessionProfileAgentId::Grok => serde_json::from_value(agent_section).map(PreparedSections::Grok),
        SessionProfileAgentId::Opencode => serde_json::from_value(agent_section).map(PreparedSections::Opencode),
    }
    .map_err(misread)?;
    Ok(PreparedManifest { profile_id, revision, account_key, prepared_at, fingerprint, agent_section, extra })
}

/// The profile version a launch asks [`read_prepared_manifest`] for (TS `expected`; its `agent` is the section type's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpectedPreparedManifest<'a> {
    pub profile_id: &'a str,
    pub revision: &'a str,
}

/// Reads `<prepared_dir>/manifest.json` and checks it is the one the launch asked for: `read_prepared_manifest::<CodexPreparedSection>(…)`.
/// What the agent host's adapters call at launch; fails only with a [`PreparedManifestError`] (fail the launch).
pub async fn read_prepared_manifest<S: PreparedSectionFor>(
    prepared_dir: &str,
    expected: ExpectedPreparedManifest<'_>,
) -> rt::Result<PreparedManifestFor<S>> {
    let Ok(text) = fs::read_file_to_string(&join(&[prepared_dir, PREPARED_MANIFEST_FILE])).await else {
        return Err(PreparedManifestError::new("The profile is not prepared for this agent (its manifest is missing).").into());
    };
    let Ok(value) = json::parse(&text) else {
        return Err(PreparedManifestError::new("The prepared profile's manifest is not valid JSON.").into());
    };
    let PreparedManifest { profile_id, revision, account_key, prepared_at, fingerprint, agent_section, extra } = parse_prepared_manifest(&value)?;
    let agent = agent_section.agent();
    let Some(agent_section) = S::from_sections(agent_section) else {
        return Err(PreparedManifestError::new(format!("The prepared directory is for {agent}, not {}.", S::AGENT)).into());
    };
    if profile_id != expected.profile_id || revision != expected.revision {
        let message = "The prepared directory is for another version of the profile; it is being prepared again.";
        return Err(PreparedManifestError::new(message).into());
    }
    Ok(PreparedManifestFor { profile_id, revision, account_key, prepared_at, fingerprint, agent_section, extra })
}

/// Writes `<dir>/manifest.json` atomically (0600), refusing one that would not read back. The preparation lifecycle calls it last, in the
/// staging directory.
pub async fn write_prepared_manifest(dir: &str, manifest: &PreparedManifest) -> rt::Result<()> {
    parse_prepared_manifest(&json::to_value(manifest))?;
    let target = join(&[dir, PREPARED_MANIFEST_FILE]);
    let tmp = join(&[dir, &format!(".{PREPARED_MANIFEST_FILE}.{}.tmp", random_uuid())]);
    let written = async {
        write_new_synced(&tmp, &format!("{}\n", json::stringify_pretty(manifest, 2))).await?;
        fs::chmod(&tmp, 0o600).await?;
        fs::rename(&tmp, &target).await
    }
    .await;
    if written.is_err() {
        let _ = fs::rm(&tmp, RmOptions::FORCE).await;
    }
    written
}

/// Writes `text` to a new 0600 file and syncs it to disk.
pub(super) async fn write_new_synced(path: &str, text: &str) -> rt::Result<()> {
    let handle = fs::open_with_mode(path, "wx", 0o600).await?;
    let written = async {
        handle.write_file(text).await?;
        handle.sync().await
    }
    .await;
    handle.close().await?;
    written
}

#[cfg(test)]
#[path = "manifest_test.rs"]
mod manifest_test;
