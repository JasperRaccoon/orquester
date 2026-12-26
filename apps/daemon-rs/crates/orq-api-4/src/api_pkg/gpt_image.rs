//! Port of packages/api/src/gpt-image.ts
//!
//! "GPT Image" (docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md): agents generate and edit images with GPT Image on a
//! ChatGPT plan behind a connected Codex account. The plugin id is declared here with its contracts, like `devices`.

use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

pub const GPT_IMAGE_PLUGIN_ID: &str = "gpt-image";

/// Where a generated image goes besides the chat (spec §7.2).
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum GptImageSaveTo {
    #[default]
    Chat,
    Project { folder: String },
}

/// The plugin's stored settings (spec §8), kept in its `settings` in plugins.json. `Default` is [`GPT_IMAGE_DEFAULT_SETTINGS`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GptImageSettings {
    /// `"auto"`, or one Codex account's id (spec §5).
    pub account: String,
    pub save_to: GptImageSaveTo,
}

impl Default for GptImageSettings {
    fn default() -> Self {
        GptImageSettings { account: "auto".into(), save_to: GptImageSaveTo::Chat }
    }
}

pub const GPT_IMAGE_DEFAULT_PROJECT_FOLDER: &str = "assets/generated";

pub static GPT_IMAGE_DEFAULT_SETTINGS: LazyLock<GptImageSettings> = LazyLock::new(GptImageSettings::default);

rt::string_enum! {
    /// Why a Codex account cannot make images now (spec §5).
    pub enum GptImageAccountBlock { NeedsReauth = "needs-reauth", FreePlan = "free-plan" }
}

/// One connected Codex account as the plugin's pane lists it. Never carries a token.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GptImageAccountInfo {
    pub id: String,
    pub label: String,
    pub email: Option<String>,
    /// The ChatGPT plan the account's token names (`plus`, `pro`, `team`, …), when known.
    pub plan: Option<String>,
    /// Absent: the account can make images.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<GptImageAccountBlock>,
}

/// GET `gpt_image_routes::SETTINGS`: the settings and what the pane needs to show them.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GptImageSettingsResponse {
    pub settings: GptImageSettings,
    pub accounts: Vec<GptImageAccountInfo>,
    /// The account `generate_image` would use now, or null when none can make images.
    pub active_account_id: Option<String>,
}

/// PUT `gpt_image_routes::SETTINGS`: a partial update; the answer is the new [`GptImageSettingsResponse`].
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateGptImageSettingsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_to: Option<GptImageSaveTo>,
}

/// TS `gptImageRoutes`.
pub mod gpt_image_routes {
    pub const SETTINGS: &str = "/api/gpt-image/settings";
}
