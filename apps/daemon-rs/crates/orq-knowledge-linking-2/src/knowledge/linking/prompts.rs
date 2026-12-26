//! Port of apps/daemon/src/knowledge/linking/prompts.ts
//!
//! Knowledge Graph linking: the prompts of a graph other than the root graph (spec
//! docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Indexing prompts").
//!
//! myKG reads its prompts from its installed package, and the shared runtime carries ONE overlay of them (`install/overlay.rs`,
//! `../mykg-prompts/<line>/`), written for the root graph's subject: saved posts about SaaS, mobile apps, SEO, AI search and paid ads. A graph about
//! anything else (legal documents, say) indexed with them would be pushed towards tactics, tools and metrics.
//!
//! So every other graph's worker chats are shown a **subject-neutral** version of each overlaid prompt (`../mykg-neutral-prompts/<line>/`, same paths,
//! same output contract, no domain wording, no suggested types) with the graph's own **subject** in it: a few lines the user wrote saying what the
//! material is and what is worth modelling. The swap happens in what the inbox broker shows (`InboxBrokerOptions::system_prompt_for`), never in the
//! runtime: task files, task ids and myKG's answer cache are untouched, and nothing is reinstalled.
//!
//! A task's system prompt is the overlaid prompt, sometimes followed by blocks myKG appends (a schema lock, the schema): the overlaid text is recognised
//! as the prompt's start (myKG trims its trailing whitespace) and replaced; whatever follows is kept. A prompt that starts with none of the overlaid
//! texts (myKG's generic repair prompts, a newer myKG's) is shown as it is.
use rt::Result;
use std::sync::LazyLock;

/// `assets/knowledge/mykg-neutral-prompts/`: subject-neutral versions of the overlay, by myKG minor line.
pub static MYKG_NEUTRAL_PROMPTS_ROOT: LazyLock<String> = LazyLock::new(|| rt::assets::path("knowledge/mykg-neutral-prompts/"));

/// Where a neutral prompt takes the graph's subject: a paragraph of its own.
pub const SUBJECT_PLACEHOLDER: &str = "{{SUBJECT}}";

/// One overlaid prompt and its neutral version, both without trailing whitespace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeutralPromptPair {
    pub file: String,
    pub overlay: String,
    pub neutral: String,
}

/// Every neutral prompt with the overlaid prompt it stands in for, of every myKG line shipped, the longest overlaid text first. A neutral prompt with
/// no overlaid one beside it is left out (it could never be recognised). Read synchronously. Defaults: `MYKG_PROMPTS_ROOT`,
/// [`MYKG_NEUTRAL_PROMPTS_ROOT`].
pub fn load_neutral_prompt_pairs(overlay_root: Option<&str>, neutral_root: Option<&str>) -> Result<Vec<NeutralPromptPair>> {
    todo!()
}

/// A neutral prompt with the subject in its place (the placeholder's paragraph goes when there is none).
pub fn fill_subject(neutral: &str, subject: &str) -> String {
    todo!()
}

/// The system prompt a worker chat is shown for a task of a graph with this subject, given the one myKG wrote: the neutral version of the overlaid
/// prompt it starts with, the subject filled in, and whatever myKG appended after it; `system` itself when it starts with no overlaid prompt. `pairs`:
/// the shipped ones when `None`, read once (an `Err` when they cannot be).
pub fn graph_system_prompt(system: &str, subject: &str, pairs: Option<&[NeutralPromptPair]>) -> Result<String> {
    todo!()
}
