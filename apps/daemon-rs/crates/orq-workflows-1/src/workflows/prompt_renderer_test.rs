//! The TS module has no test of its own: these cover what it adds to the shared resolver.
use super::*;
use orq_api_5::api_pkg::GitStatusResponse;
use rt::Error;
use serde_json::json;

struct Git {
    works: bool,
}
#[async_trait(?Send)]
impl GitStatusReader for Git {
    async fn status(&self, cwd: &str) -> Result<GitStatusResponse> {
        assert_eq!(cwd, "/w/ws/app");
        if !self.works {
            return Err(Error::new("git is gone"));
        }
        let status = json!({
            "isRepo": true, "branch": "main", "detached": false, "upstream": null, "ahead": 0, "behind": 0, "lastFetched": null, "files": []
        });
        Ok(rt::json::from_value(status).unwrap())
    }
}
#[async_trait(?Send)]
impl PromptGit for Git {
    async fn working_diff(&self, _cwd: &str, _max_bytes: i64) -> Result<GitWorkingDiffResponse> {
        Ok(rt::json::from_value(json!({ "isRepo": true, "diff": "+one", "truncated": false, "untracked": [] })).unwrap())
    }
}

fn renderer(works: bool) -> Rc<dyn PromptRenderer> {
    create_prompt_renderer(PromptRendererDeps {
        git: Rc::new(Git { works }),
        saved_prompts: Rc::new(|_| None),
        now: Some(Rc::new(|| Date::parse("2026-09-28T23:30:00.000Z"))),
    })
}

fn input(body: &str) -> PromptRenderInput {
    PromptRenderInput {
        body: body.into(),
        project_path: "/w/ws/app".into(),
        time_zone: "Asia/Tokyo".into(),
        agent_label: Some("Claude".into()),
        model_label: None,
    }
}

#[rt::test]
async fn renders_git_labels_and_the_date_in_the_workflows_zone() {
    let text = renderer(true).render(input("{project} {branch} {date} [{agent}|{model}] {diff}")).await.unwrap().unwrap();
    assert!(text.starts_with("app main 2026-09-29 [Claude|] "), "{text}");
    assert!(text.contains("+one"), "{text}");
}

#[rt::test]
async fn a_failed_read_names_the_variables_that_needed_it() {
    let reason = renderer(false).render(input("{changedFiles} on {branch}, {date}")).await.unwrap().unwrap_err();
    assert_eq!(reason, "Couldn't read git status: git is gone (needed by {changedFiles}, {branch})");
}
