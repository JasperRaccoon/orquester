//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ConfigRequirements.ts
use serde::{Deserialize, Serialize};
use indexmap::IndexMap;
use crate::agent_host::adapters::codex::generated::protocol::{PathUri, WebSearchMode};
use crate::agent_host::adapters::codex::generated::protocol::v2::{ApplicationRequirements, ApprovalsReviewer, AskForApproval, AutoReviewRequirements, BrowserUseRequirements, CliAuthCredentialsStoreMode, ComputerUseRequirements, FeedbackRequirements, InAppBrowserRequirements, ManagedHooksRequirements, ModelsRequirements, NetworkRequirements, ResidencyRequirement, SandboxMode, WindowsSandboxSetupMode};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigRequirements {
    #[serde(deserialize_with = "crate::lenient::field")]
    pub cli_auth_credentials_store: Option<CliAuthCredentialsStoreMode>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub chatgpt_base_url: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub additional_developer_instructions: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_approval_policies: Option<Vec<AskForApproval>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_approvals_reviewers: Option<Vec<ApprovalsReviewer>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_sandbox_modes: Option<Vec<SandboxMode>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_windows_sandbox_implementations: Option<Vec<WindowsSandboxSetupMode>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_permission_profiles: Option<IndexMap<String, bool>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub default_permissions: Option<String>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allowed_web_search_modes: Option<Vec<WebSearchMode>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_managed_hooks_only: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_browser_and_computer_use: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_appshots: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_remote_control: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub computer_use: Option<ComputerUseRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub browser_use: Option<BrowserUseRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub in_app_browser: Option<InAppBrowserRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub feature_requirements: Option<IndexMap<String, bool>>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub hooks: Option<ManagedHooksRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub enforce_residency: Option<ResidencyRequirement>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub network: Option<NetworkRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub application: Option<ApplicationRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub auto_review: Option<AutoReviewRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub models: Option<ModelsRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub sqlite_home: Option<PathUri>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub log_dir: Option<PathUri>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub model_catalog_json: Option<PathUri>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub check_for_update_on_startup: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub allow_login_shell: Option<bool>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub feedback: Option<FeedbackRequirements>,
    #[serde(deserialize_with = "crate::lenient::field")]
    pub windows_sandbox_private_desktop: Option<bool>,
}
