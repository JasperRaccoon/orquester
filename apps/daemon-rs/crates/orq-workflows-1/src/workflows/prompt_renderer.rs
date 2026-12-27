//! Port of apps/daemon/src/workflows/prompt-renderer.ts
//!
//! Automated workflows: saved-prompt `{variables}` rendered daemon-side for agent blocks (spec §5.3): the shared resolver
//! (`resolve_prompt_variables`) over a GitService-backed source, `{date}`/`{time}` in the WORKFLOW's time zone (the daemon's own
//! zone is not the user's). A failed git read renders nothing: the block fails naming the variables, never a prompt missing them.
use super::contracts::{PromptRenderInput, PromptRendered, PromptRenderer, SavedPromptBody};
use super::projects::GitStatusReader;
use async_trait::async_trait;
use orq_api_5::api_pkg::prompt_variables::{PromptVariableSource, PromptVariablesResult, resolve_prompt_variables};
use orq_api_5::api_pkg::GitWorkingDiffResponse;
use rt::Result;
use rt::date::Date;
use std::rc::Rc;

/// `Pick<GitService, "status" | "workingDiff">`: [`PromptRendererDeps::git`].
#[async_trait(?Send)]
pub trait PromptGit: GitStatusReader {
    async fn working_diff(&self, cwd: &str, max_bytes: i64) -> Result<GitWorkingDiffResponse>;
}

/// `savedPrompts.get(id)`.
pub type SavedPromptLookup = Rc<dyn Fn(&str) -> Option<SavedPromptBody>>;

/// What [`create_prompt_renderer`] runs on.
#[derive(Clone)]
pub struct PromptRendererDeps {
    pub git: Rc<dyn PromptGit>,
    pub saved_prompts: SavedPromptLookup,
    /// Default: `new Date()`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
}

/// `createPromptRenderer`'s object.
struct GitPromptRenderer {
    deps: PromptRendererDeps,
}

#[async_trait(?Send)]
impl PromptRenderer for GitPromptRenderer {
    async fn render(&self, input: PromptRenderInput) -> Result<PromptRendered> {
        let (status_git, diff_git) = (self.deps.git.clone(), self.deps.git.clone());
        let source = PromptVariableSource {
            time_zone: Some(input.time_zone),
            agent_label: input.agent_label,
            model_label: input.model_label,
            ..PromptVariableSource::new(
                input.project_path,
                Rc::new(move |path, _signal| {
                    let git = status_git.clone();
                    Box::pin(async move { git.status(&path).await })
                }),
                Rc::new(move |path, max_bytes, _signal| {
                    let git = diff_git.clone();
                    Box::pin(async move { git.working_diff(&path, max_bytes).await })
                }),
                self.deps.now.clone().unwrap_or_else(|| Rc::new(Date::now)),
            )
        };
        Ok(match resolve_prompt_variables(&input.body, source).await {
            PromptVariablesResult::Ok { text } => Ok(text),
            PromptVariablesResult::Failed { reason, variables, .. } => {
                let names = variables.iter().map(|name| format!("{{{name}}}")).collect::<Vec<_>>().join(", ");
                Err(if names.is_empty() { reason } else { format!("{reason} (needed by {names})") })
            }
        })
    }
    fn saved_prompt_body(&self, prompt_id: &str) -> Option<SavedPromptBody> {
        (self.deps.saved_prompts)(prompt_id)
    }
}

/// The renderer over the daemon's git and saved prompts.
pub fn create_prompt_renderer(deps: PromptRendererDeps) -> Rc<dyn PromptRenderer> {
    Rc::new(GitPromptRenderer { deps })
}

#[cfg(test)]
#[path = "prompt_renderer_test.rs"]
mod prompt_renderer_test;
