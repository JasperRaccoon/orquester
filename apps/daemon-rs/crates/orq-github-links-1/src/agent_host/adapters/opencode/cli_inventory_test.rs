//! Port of apps/daemon/src/agent-host/adapters/opencode/cli-inventory.test.ts
//!
//! The CLI fallback inventory (spec §4.5 "Catalogue fallbacks").
//!
//! The parser fixtures below are verbatim shapes from the real `opencode 1.18.5`: `models --verbose`, `agent list` and `debug skill` were
//! each run and their output shortened, not invented.
use super::*;
use rt::Deferred;
use rt::promise::tick;
use rt::stream::{Event, Readable, Writable};

// parse_models_cli_output

const MODELS_OUTPUT: &str = r#"opencode/big-pickle
{
  "id": "big-pickle",
  "providerID": "opencode",
  "name": "Big Pickle",
  "variants": {
    "low": { "reasoning": { "effort": "low" } },
    "high": { "reasoning": { "effort": "high" } }
  }
}
openrouter/google/gemini-3.1-flash-lite
{
  "id": "google/gemini-3.1-flash-lite",
  "providerID": "openrouter",
  "name": "Gemini 3.1 Flash Lite"
}
"#;

fn model<'a>(list: &'a ProviderListResponse, provider: &str, model: &str) -> Option<&'a OpenCodeModelRow> {
    list.all.iter().find(|row| row.id == provider)?.models.as_ref()?.get(model)?.as_ref()
}
fn model_name<'a>(list: &'a ProviderListResponse, provider: &str, id: &str) -> Option<&'a str> {
    model(list, provider, id)?.name.as_deref()
}
fn connected(list: &ProviderListResponse) -> Vec<&str> {
    let mut all: Vec<&str> = list.connected.iter().map(String::as_str).collect();
    all.sort();
    all
}

/// models --verbose yields providers, models and the connected list
#[rt::test(paused)]
async fn models_verbose_yields_providers_models_and_the_connected_list() {
    let h = harness(Mode::Ok);
    let list = h.load().await.unwrap().providers;
    assert_eq!(connected(&list), ["opencode", "openrouter"]);
    assert_eq!(model_name(&list, "opencode", "big-pickle"), Some("Big Pickle"));
    let variants = model(&list, "opencode", "big-pickle").unwrap().variants.as_ref().unwrap();
    assert_eq!(variants.keys().collect::<Vec<_>>(), ["low", "high"]);
    // §4.5: the slug splits on the FIRST slash, so a nested model id survives.
    assert_eq!(model_name(&list, "openrouter", "google/gemini-3.1-flash-lite"), Some("Gemini 3.1 Flash Lite"));
}

/// a body line that looks like a slug does not flush the model
#[rt::test(paused)]
async fn a_body_line_that_looks_like_a_slug_does_not_flush_the_model() {
    // T3 learned this the hard way: an OpenRouter model whose `id` is `vendor/model` produces a body line with no interior whitespace
    // that also matches the slug pattern. Without the `{`-guard plus the "only outside a body" rule, the model is silently dropped.
    let output = "openrouter/vendor/model-x\n{\n\"id\":\n\"vendor/model-x\",\n\"name\": \"Model X\"\n}\n";
    let list = harness(Mode::Ok).models(output).load().await.unwrap().providers;
    assert_eq!(list.connected, ["openrouter"]);
    assert_eq!(list.all[0].models.as_ref().unwrap()["vendor/model-x"].as_ref().unwrap().name.as_deref(), Some("Model X"));
}

/// an unparseable body drops that one model, never the catalogue
#[rt::test(paused)]
async fn an_unparseable_body_drops_that_one_model_never_the_catalogue() {
    let output = r#"good/one
{ "id": "one", "name": "One" }
bad/two
{ this is not json
good/three
{ "id": "three", "name": "Three" }
"#;
    let list = harness(Mode::Ok).models(output).load().await.unwrap().providers;
    assert_eq!(model_name(&list, "good", "one"), Some("One"));
    assert_eq!(model_name(&list, "good", "three"), Some("Three"));
    assert!(!list.all.iter().any(|provider| provider.id == "bad"));
}

/// Not in the TS suite: a body that is JSON but no object is a model without fields, except `null`, which only names its provider.
#[rt::test(paused)]
async fn a_body_that_is_no_object_is_a_model_without_fields() {
    let output = "a/list\n[\"other\", \"Other\"]\nb/null\nnull\nc/odd\n{ \"id\": null, \"name\": 5, \"limit\": { \"context\": 9 } }\n";
    let list = harness(Mode::Ok).models(output).load().await.unwrap().providers;
    assert_eq!(list.connected, ["a", "b", "c"]);
    assert_eq!(model(&list, "a", "list"), Some(&OpenCodeModelRow { id: Some("list".into()), ..Default::default() }));
    assert_eq!(list.all[1].models.as_ref().map(IndexMap::len), Some(0));
    let odd = model(&list, "c", "odd").unwrap();
    assert_eq!((odd.id.as_deref(), odd.name.as_deref()), (Some("odd"), None));
    assert_eq!(odd.limit.unwrap().context, Some(9.0));
}

/// empty output is an empty catalogue, not a throw
#[rt::test(paused)]
async fn empty_output_is_an_empty_catalogue_not_a_throw() {
    let inventory = harness(Mode::Ok).models("").load().await.unwrap();
    assert_eq!(inventory.providers, ProviderListResponse::default());
}

// parse_agent_list_cli_output

const AGENTS_OUTPUT: &str = r#"build (primary)
  [
  { "permission": "*", "action": "allow", "pattern": "*" }
]
explore (subagent)
  []
title (primary)
  []
"#;

/// agent list yields name, mode and the hidden flag the CLI omits
#[rt::test(paused)]
async fn agent_list_yields_name_mode_and_the_hidden_flag_the_cli_omits() {
    let agents = harness(Mode::Ok).load().await.unwrap().agents;
    let rows: Vec<_> = agents.iter().map(|agent| (agent.name.as_str(), agent.mode.clone().unwrap(), agent.hidden)).collect();
    assert_eq!(
        rows,
        [
            ("build", OpenCodeAgentMode::Primary, Some(false)),
            ("explore", OpenCodeAgentMode::Subagent, Some(false)),
            // `title` is always hidden in OpenCode but `agent list` does not say so.
            ("title", OpenCodeAgentMode::Primary, Some(true)),
        ]
    );
}

/// agent list tolerates an empty body and trailing whitespace
#[rt::test(paused)]
async fn agent_list_tolerates_an_empty_body_and_trailing_whitespace() {
    let h = harness(Mode::Ok).agents("plan (primary)\n");
    let agents = h.load().await.unwrap().agents;
    assert_eq!(agents.iter().map(|agent| agent.name.as_str()).collect::<Vec<_>>(), ["plan"]);
    let h = h.agents("");
    assert_eq!(h.load().await.unwrap().agents, []);
}

// parse_skills_cli_output

/// debug skill yields name/description/location and drops the huge body
#[rt::test(paused)]
async fn debug_skill_yields_name_description_location_and_drops_the_huge_body() {
    let output = json::stringify(&json!([
        {
            "name": "customize-opencode",
            "description": "Use ONLY when editing opencode's own configuration.",
            "location": "<built-in>",
            "content": "x".repeat(10_000)
        },
        { "name": "no-location" },
        { "notASkill": true }
    ]));
    let skills = harness(Mode::Ok).skills(output).load().await.unwrap().skills;
    assert_eq!(skills.len(), 2);
    assert_eq!(skills[0].name.as_deref(), Some("customize-opencode"));
    assert_eq!(skills[0].location.as_deref(), Some("<built-in>"));
    // `content` inlines every skill body: megabytes this snapshot never renders.
    assert!(json::to_value(&skills[0]).get("content").is_none());
    assert_eq!(skills[1].name.as_deref(), Some("no-location"));
}

/// a TRUNCATED skill array still yields every skill that arrived whole
#[rt::test(paused)]
async fn a_truncated_skill_array_still_yields_every_skill_that_arrived_whole() {
    // Measured: `opencode debug skill` answers 265 625 bytes to a file and 218 171 through a pipe, for the identical command: the
    // Bun-compiled binary truncates non-TTY stdout (§4.5's reason for preferring the SDK `GET /skill` on the live path). A plain
    // `JSON.parse` of that loses ALL 24 skills; this recovers the complete ones.
    let whole = json::stringify(&json!([
        { "name": "first", "description": "one", "location": "/a", "content": "x".repeat(200) },
        { "name": "second", "description": "two", "location": "/b", "content": "y".repeat(200) },
        { "name": "third", "description": "three", "location": "/c", "content": "z".repeat(200) }
    ]));
    let cut = &whole[..whole.len() - 180];
    assert!(json::parse(cut).is_err(), "the fixture really is truncated");

    let skills = harness(Mode::Ok).skills(cut).load().await.unwrap().skills;
    let names: Vec<_> = skills.iter().map(|skill| skill.name.as_deref().unwrap()).collect();
    assert_eq!(names, ["first", "second"], "the two complete objects survive; the severed third is dropped");
    assert_eq!(skills[0].location.as_deref(), Some("/a"));
}

/// malformed skill output degrades to an empty list
#[rt::test(paused)]
async fn malformed_skill_output_degrades_to_an_empty_list() {
    let mut h = harness(Mode::Ok);
    for output in ["not json", "{}", ""] {
        h = h.skills(output);
        assert_eq!(h.load().await.unwrap().skills, [], "{output:?}");
    }
}

// load_inventory_from_cli

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Ok,
    Retry,
    OptionalFailure,
    Unavailable,
}

#[derive(Default)]
struct Counts {
    live: Cell<usize>,
    peak: Cell<usize>,
    models_started: Cell<usize>,
}

/// The CLI is external: supply its raw stdout and exit status, leaving the real stream reader, parser and retry policy under test. The
/// spawn plumbing itself is exercised by `snapshot_budget_test.rs`'s cwd-less refresh. The clock is paused, so that the retry pause and
/// the probe deadlines cost no time.
struct Harness {
    mode: Mode,
    models: String,
    agents: String,
    skills: String,
    counts: Rc<Counts>,
}

fn harness(mode: Mode) -> Harness {
    Harness { mode, models: MODELS_OUTPUT.into(), agents: AGENTS_OUTPUT.into(), skills: "[]".into(), counts: Rc::default() }
}

impl Harness {
    fn models(mut self, output: impl Into<String>) -> Self {
        self.models = output.into();
        self
    }
    fn agents(mut self, output: impl Into<String>) -> Self {
        self.agents = output.into();
        self
    }
    fn skills(mut self, output: impl Into<String>) -> Self {
        self.skills = output.into();
        self
    }

    async fn load(&self) -> Result<OpenCodeInventory> {
        let (mode, counts) = (self.mode, self.counts.clone());
        let (models, agents, skills) = (self.models.clone(), self.agents.clone(), self.skills.clone());
        let spawn: OpenCodeCliSpawn = Rc::new(move |args| {
            let is_model = args[0] == "models";
            if is_model {
                counts.models_started.set(counts.models_started.get() + 1);
            }
            let code = match mode {
                Mode::Unavailable if is_model => 127,
                Mode::Retry if is_model && counts.models_started.get() == 1 => 1,
                Mode::OptionalFailure if !is_model => 2,
                _ => 0,
            };
            let output = match args[0].as_str() {
                _ if code != 0 => String::new(),
                "models" => models.clone(),
                "agent" => agents.clone(),
                _ => skills.clone(),
            };
            Ok(fake_child(counts.clone(), output, code))
        });
        probe_inventory(spawn, None, None).await
    }
}

fn fake_child(counts: Rc<Counts>, output: String, code: i64) -> Rc<ProviderChild> {
    counts.live.set(counts.live.get() + 1);
    counts.peak.set(counts.peak.get().max(counts.live.get()));
    let (stdout, stderr) = (Readable::manual(), Readable::manual());
    let closed: Deferred<ChildExitReason> = Deferred::new();
    let exited = closed.promise();
    let (out, err) = (stdout.clone(), stderr.clone());
    rt::spawn(async move {
        tick().await;
        let read = out.once(Event::End);
        if !output.is_empty() {
            out.push(output);
        }
        out.push_eof();
        err.push_eof();
        let _ = read.await;
        // EOF is not process exit: keep this child live for another turn so starting the next SQLite probe on stdout end would fail
        // the peak check.
        tick().await;
        counts.live.set(counts.live.get() - 1);
        closed.resolve(ChildExitReason::Exit { code });
    })
    .detach();
    let (ended, reason, gone) = (exited.clone(), exited.clone(), exited.clone());
    Rc::new(ProviderChild {
        pid: None,
        stdin: Writable::null(),
        stdout,
        stderr,
        process: None,
        box_: None,
        exited,
        has_exited: Rc::new(move || ended.is_settled()),
        exit_reason: Rc::new(move || reason.peek()),
        kill: Rc::new(move |_| gone.clone()),
    })
}

/// the three probes run SEQUENTIALLY — concurrent runs hit one SQLite file
#[rt::test(paused)]
async fn the_three_probes_run_sequentially() {
    let h = harness(Mode::Ok);
    let inventory = h.load().await.unwrap();
    assert_eq!(h.counts.peak.get(), 1, "provider CLI processes never overlap");
    assert_eq!(connected(&inventory.providers), ["opencode", "openrouter"]);
    assert!(inventory.agents.iter().any(|agent| agent.name == "build"));
}

/// a non-zero exit is retried once and recovers the catalogue sequentially
#[rt::test(paused)]
async fn a_non_zero_exit_is_retried_once_and_recovers_the_catalogue_sequentially() {
    let h = harness(Mode::Retry);
    let inventory = h.load().await.unwrap();
    assert_eq!(h.counts.peak.get(), 1);
    assert_eq!(h.counts.models_started.get(), 2);
    assert_eq!(connected(&inventory.providers), ["opencode", "openrouter"]);
}

/// agents and skills may each degrade to an empty list
#[rt::test(paused)]
async fn agents_and_skills_may_each_degrade_to_an_empty_list() {
    let inventory = harness(Mode::OptionalFailure).load().await.unwrap();
    assert_eq!(inventory.agents, []);
    assert_eq!(inventory.skills, []);
    assert_eq!(connected(&inventory.providers), ["opencode", "openrouter"]);
}

/// a models failure rejects — that one IS the catalogue
#[rt::test(paused)]
async fn a_models_failure_rejects() {
    let h = harness(Mode::Unavailable);
    let error = h.load().await.unwrap_err();
    assert!(re!(r"models --verbose.*exited with code 127").test(error.message()), "{}", error.message());
    assert_eq!(h.counts.models_started.get(), 2, "a permanent failure stops after one retry");
}

// load_models_from_cli (not in the TS suite)

/// A CLI that cannot be started is tried twice, and the failure says why.
#[rt::test(paused)]
async fn models_alone_fail_with_the_reason_the_cli_did_not_start() {
    let tries = Rc::new(Cell::new(0));
    let count = tries.clone();
    let spawn: OpenCodeCliSpawn = Rc::new(move |_| {
        count.set(count.get() + 1);
        Err(Error::new("no box"))
    });
    let error = load_models_from_cli(LoadModelsFromCliInput { spawn, signal: None }).await.unwrap_err();
    assert_eq!(error.message(), "OpenCode `models --verbose` no box.");
    assert_eq!(tries.get(), 2);
}

/// A child that never exits is killed at the deadline, and the retry gets its own.
#[rt::test(paused)]
async fn models_alone_kill_a_child_that_never_exits_and_try_again() {
    let (tries, kills) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let (count, killed) = (tries.clone(), kills.clone());
    let spawn: OpenCodeCliSpawn = Rc::new(move |_| {
        count.set(count.get() + 1);
        if count.get() > 1 {
            return Ok(fake_child(Rc::default(), MODELS_OUTPUT.into(), 0));
        }
        let closed: Deferred<ChildExitReason> = Deferred::new();
        let (exited, reason, ended, killed) = (closed.promise(), closed.promise(), closed.promise(), killed.clone());
        Ok(Rc::new(ProviderChild {
            pid: None,
            stdin: Writable::null(),
            stdout: Readable::manual(),
            stderr: Readable::manual(),
            process: None,
            box_: None,
            exited: exited.clone(),
            has_exited: Rc::new(move || ended.is_settled()),
            exit_reason: Rc::new(move || reason.peek()),
            kill: Rc::new(move |_| {
                killed.set(killed.get() + 1);
                closed.resolve(ChildExitReason::Exit { code: 0 });
                exited.clone()
            }),
        }))
    });
    let models = load_models_from_cli(LoadModelsFromCliInput { spawn, signal: None }).await.unwrap();
    assert_eq!(connected(&models), ["opencode", "openrouter"]);
    assert_eq!(tries.get(), 2);
    assert!(kills.get() >= 1);
}
