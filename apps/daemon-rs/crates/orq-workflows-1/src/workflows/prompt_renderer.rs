//! Port of apps/daemon/src/workflows/prompt-renderer.ts
//!
//! Automated workflows: saved-prompt `{variables}` rendered daemon-side for agent blocks (spec §5.3): the shared resolver
//! (`resolve_prompt_variables`) over a GitService-backed source, `{date}`/`{time}` in the WORKFLOW's time zone (the daemon's own
//! zone is not the user's). A failed git read renders nothing: the block fails naming the variables, never a prompt missing them.
use super::contracts::{PromptRenderInput, PromptRendered, PromptRenderer, SavedPromptBody};
use super::projects::GitStatusReader;
use async_trait::async_trait;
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
        todo!("{}", input.body)
    }
    fn saved_prompt_body(&self, prompt_id: &str) -> Option<SavedPromptBody> {
        (self.deps.saved_prompts)(prompt_id)
    }
}

/// The renderer over the daemon's git and saved prompts.
pub fn create_prompt_renderer(deps: PromptRendererDeps) -> Rc<dyn PromptRenderer> {
    Rc::new(GitPromptRenderer { deps })
}
