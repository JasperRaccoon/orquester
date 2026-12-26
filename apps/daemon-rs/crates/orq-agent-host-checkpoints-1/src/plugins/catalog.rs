//! Port of apps/daemon/src/plugins/catalog.ts
//!
//! The built-in plugins Settings → Plugins lists (spec §5.2). Static on purpose: a later built-in plugin needs an entry here and its own
//! service handler, and there is no generic plugin runtime.
use orq_api_5::api_pkg::{PluginEngineInfo, PluginId, PluginPlatformSupport, PluginScope, PluginSource, TsCheckerEngine};

/// A catalog entry's [`PluginSource`]: `.into()` makes the wire one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginCatalogSource {
    pub label: &'static str,
    pub url: &'static str,
}
impl From<PluginCatalogSource> for PluginSource {
    fn from(source: PluginCatalogSource) -> Self {
        Self { label: source.label.to_owned(), url: source.url.to_owned() }
    }
}

const ORQUESTER: PluginCatalogSource = PluginCatalogSource { label: "JasperRaccoon/orquester", url: "https://github.com/JasperRaccoon/orquester" };
const TS_RUST: PluginCatalogSource = PluginCatalogSource { label: "pingdotgg/ts-rust", url: "https://github.com/pingdotgg/ts-rust" };

/// A plugin's display fields and kind, as `PluginInfo` carries them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginCatalogEntry {
    pub id: PluginId,
    pub name: &'static str,
    pub description: &'static str,
    pub source: PluginCatalogSource,
    pub provider: &'static str,
    pub scope: PluginScope,
    pub updates: bool,
}

/// Every built-in plugin, in display order.
pub static BUILT_IN_PLUGINS: &[PluginCatalogEntry] = &[
    PluginCatalogEntry {
        id: PluginId::TsRust,
        name: "Better TS Typecheck",
        description: "Use tsrs or tsc-rs, native ports of TypeScript 7, instead of tsc for faster typechecking.",
        source: TS_RUST,
        provider: "Community",
        scope: PluginScope::Global,
        updates: true,
    },
    // Ships with the app (the UI bundles @excalidraw/excalidraw); turning it on only shows the whiteboard in every project's Tools menu.
    PluginCatalogEntry {
        id: PluginId::Excalidraw,
        name: "Excalidraw Whiteboard",
        description: "Sketch hand-drawn diagrams in a whiteboard tab, saved as .excalidraw files in the project.",
        source: PluginCatalogSource { label: "excalidraw/excalidraw", url: "https://github.com/excalidraw/excalidraw" },
        provider: "Community",
        scope: PluginScope::Global,
        updates: false,
    },
    // Part of Orquester (no download); the secret-files service watches clones, and agents run commands with the named secrets (`secrets/`),
    // only while it's on. The id stays for stored settings.
    PluginCatalogEntry {
        id: PluginId::SecretFiles,
        name: "Secrets management",
        description: "Keep secrets your agents use without reading them, and each repo's secret files (.env and others) synced to every clone.",
        source: ORQUESTER,
        provider: "Orquester",
        scope: PluginScope::Global,
        updates: false,
    },
    // Part of Orquester; the box service (`boxes`) runs only while it's on.
    PluginCatalogEntry {
        id: PluginId::EphemeralVms,
        name: "Ephemeral AI VMs",
        description: "Run projects and agent tasks on rented Linux, GPU, Windows and macOS boxes from your own cloud accounts.",
        source: ORQUESTER,
        provider: "Orquester",
        scope: PluginScope::Global,
        updates: false,
    },
    // Downloads uv, a pinned myKG venv and an embedding model under its runtime/ dir (`knowledge/install`); the knowledge service runs only
    // while it's on.
    PluginCatalogEntry {
        id: PluginId::KnowledgeGraph,
        name: "Knowledge Graph",
        description: "Turn the posts and notes you save from chats into a searchable knowledge graph your agents use, built with myKG.",
        source: PluginCatalogSource { label: "SenolIsci/mykg", url: "https://github.com/SenolIsci/mykg" },
        provider: "Community",
        scope: PluginScope::Global,
        updates: true,
    },
    // Part of Orquester; the device service (`devices`) runs only while it's on. Its tools (Android SDK, expo-device-hub, agent-device)
    // install from Settings → Devices.
    PluginCatalogEntry {
        id: PluginId::Devices,
        name: "Device simulators",
        description: "Run iOS simulators and Android emulators next to your chats; agents drive them and you watch live.",
        source: ORQUESTER,
        provider: "Orquester",
        scope: PluginScope::Global,
        updates: false,
    },
    // Part of Orquester; `generate_image` calls the ChatGPT image endpoint with a connected Codex account's login, only while it's on.
    PluginCatalogEntry {
        id: PluginId::GptImage,
        name: "GPT Image",
        description: "Let your agents generate and edit images with GPT Image on a connected ChatGPT plan.",
        source: ORQUESTER,
        provider: "Orquester",
        scope: PluginScope::Global,
        updates: false,
    },
];

/// The plugin's entry. Every [`PluginId`] has one, so TS's `No built-in plugin "…".` cannot happen.
pub fn plugin_catalog_entry(id: PluginId) -> &'static PluginCatalogEntry {
    &BUILT_IN_PLUGINS[match id {
        PluginId::TsRust => 0,
        PluginId::Excalidraw => 1,
        PluginId::SecretFiles => 2,
        PluginId::EphemeralVms => 3,
        PluginId::KnowledgeGraph => 4,
        PluginId::Devices => 5,
        PluginId::GptImage => 6,
    }]
}

/// `PluginEngineInfo` without its `platform`, which is the service's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TsCheckerEngineEntry {
    pub id: TsCheckerEngine,
    pub label: &'static str,
    pub description: &'static str,
    pub source: PluginCatalogSource,
}
impl TsCheckerEngineEntry {
    /// `{ ...entry, platform }`.
    pub fn info(&self, platform: PluginPlatformSupport) -> PluginEngineInfo {
        PluginEngineInfo { id: self.id, label: self.label.to_owned(), description: self.description.to_owned(), source: self.source.into(), platform }
    }
}

/// The engines "Better TS Typecheck" can run, in display order.
pub static TS_CHECKER_ENGINE_CATALOG: &[TsCheckerEngineEntry] = &[
    TsCheckerEngineEntry {
        id: TsCheckerEngine::Tsrs,
        label: "tsrs",
        description: "The fastest. For Linux and Apple Silicon Macs.",
        source: PluginCatalogSource { label: "oxc-project/tsrs", url: "https://github.com/oxc-project/tsrs" },
    },
    TsCheckerEngineEntry { id: TsCheckerEngine::TscRs, label: "tsc-rs", description: "Also runs on Windows and Intel Macs.", source: TS_RUST },
];

/// The engine's entry. Every [`TsCheckerEngine`] has one, so TS's `No TypeScript engine "…".` cannot happen.
pub fn ts_checker_engine_entry(id: TsCheckerEngine) -> &'static TsCheckerEngineEntry {
    &TS_CHECKER_ENGINE_CATALOG[match id {
        TsCheckerEngine::Tsrs => 0,
        TsCheckerEngine::TscRs => 1,
    }]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_id_finds_its_own_entry() {
        for id in PluginId::ALL {
            assert_eq!(plugin_catalog_entry(*id).id, *id);
        }
        for id in TsCheckerEngine::ALL {
            assert_eq!(ts_checker_engine_entry(*id).id, *id);
        }
    }
}
