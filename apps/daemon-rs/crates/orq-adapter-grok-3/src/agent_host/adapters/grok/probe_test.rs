//! Port of apps/daemon/src/agent-host/adapters/grok/probe.test.ts
//!
//! The Grok catalogue: models, defaults and windows as `initialize._meta.modelState` states them, and `grok inspect --json`.
use super::*;
use orq_agent_host_boxes_1::agent_host::adapter::LogDetail;
use rt::fs;
use rt::testing::temp_dir;

/// each model carries its `totalContextTokens` as its context window, when it states one
#[test]
fn each_model_carries_its_context_window_when_it_states_one() {
    let initialize: InitializeResponse = json::from_value(json!({
        "protocolVersion": 1,
        "_meta": {
            "modelState": {
                "currentModelId": "grok-code",
                "availableModels": [
                    { "modelId": "grok-code", "name": "Grok Code", "_meta": { "totalContextTokens": 500_000 } },
                    { "modelId": "grok-mini", "name": "Grok Mini", "_meta": { "totalContextTokens": "lots" } },
                    { "modelId": "grok-old", "name": "Grok Old", "_meta": { "totalContextTokens": 0 } },
                    { "modelId": "grok-bare", "name": "Grok Bare" }
                ]
            }
        }
    }))
    .unwrap();
    let models = models_from_initialize(&initialize);
    let rows: Vec<_> =
        models.iter().map(|model| (model.slug.as_str(), model.context_window, model.is_default == Some(true), model.auto_compact.clone())).collect();
    let auto_compact = ProviderModelAutoCompact { key: "grok-code".into(), max_tokens: Some(475_000), default_tokens: Some(425_000), origin: rt::Origin::new() };
    assert_eq!(
        rows,
        [
            ("grok-code", Some(500_000), true, Some(auto_compact)),
            ("grok-mini", None, false, None),
            ("grok-old", None, false, None),
            ("grok-bare", None, false, None),
        ]
    );
}

/// a skill's text survives a character split between two reads of `grok inspect --json`
#[rt::test]
async fn a_skills_text_survives_a_character_split_between_two_reads() {
    let dir = temp_dir("orq-grok-probe-");
    // `sh inspect --json`, in a directory that has an `inspect` script. More than one pipe read of three-byte characters.
    let description = "\u{2014}".repeat(200_000);
    let report = json!({ "skills": [{ "name": "pdf", "source": { "path": "/skills/pdf" }, "description": &description }] });
    fs::write_file(&dir.join("inspect"), "cat skills.json\n").await.unwrap();
    fs::write_file(&dir.join("skills.json"), report.to_string()).await.unwrap();
    let env = Env::from_iter([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let skills = probe_skills("/bin/sh", &env, &dir, None).await.unwrap().unwrap();
    assert_eq!(skills.len(), 1);
    assert!(skills[0].description.as_deref() == Some(description.as_str()), "no replacement character");
}

/// The warnings of a logger, `[message, detail]`.
#[derive(Default)]
struct Warnings(RefCell<Vec<(String, Value)>>);
impl AdapterLogger for Warnings {
    fn debug(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn info(&self, _: &str, _: Option<LogDetail<'_>>) {}
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        let Some(LogDetail::Value(detail)) = detail else { panic!("a detail") };
        self.0.borrow_mut().push((message.to_owned(), detail));
    }
    fn error(&self, _: &str, _: Option<LogDetail<'_>>) {}
}

/// a `grok inspect` that gives no skills to read is logged with why
#[rt::test]
async fn an_inspect_without_skills_is_logged_with_why() {
    let dir = temp_dir("orq-grok-probe-");
    let env = Env::from_iter([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let failures = [
        ("echo 'bad config, Bearer abc.def' >&2\nexit 3\n", "grok inspect --json exited with code 3: bad config, Bearer [redacted]"),
        ("echo nonsense\n", "grok inspect --json printed no report that reads"),
    ];
    for (script, error) in failures {
        fs::write_file(&dir.join("inspect"), script).await.unwrap();
        let logger = Warnings::default();
        assert_eq!(probe_skills("/bin/sh", &env, &dir, Some(&logger)).await.unwrap(), None);
        assert_eq!(*logger.0.borrow(), [("grok: could not list the skills".to_owned(), json!({ "error": error }))]);
    }
}
