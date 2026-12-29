use super::*;
use orq_api_5::api_pkg::{WORKFLOW_BLOCK_GUIDES, WorkflowNodeType};
use crate::plugins::session_env::set_session_node_preload;

const PRELOAD: &str = "/srv/orq/daemon/plugins/ts-rust/preload.cjs";

fn sandbox_env(env: &[(&str, &str)]) -> Env {
    build_sandbox_env(&SandboxEnvInput {
        run_id: "run-1".into(),
        workflow_id: "wf-1".into(),
        env: env.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect(),
        tmp_dir: "/srv/orq/tmp".into(),
    })
    .unwrap()
}

/// no preload active: NODE_OPTIONS is the block's own, or absent
#[rt::test]
async fn no_preload_active_node_options_is_the_blocks_own_or_absent() {
    set_session_node_preload(None);
    rt::env::set("NODE_OPTIONS", "--no-deprecation");
    assert!(!sandbox_env(&[]).contains_key("NODE_OPTIONS"), "the daemon's NODE_OPTIONS is never inherited");
    assert_eq!(sandbox_env(&[("NODE_OPTIONS", "--no-warnings")])["NODE_OPTIONS"], "--no-warnings");
}

/// a preload active: required alone, or appended after the block's NODE_OPTIONS
#[rt::test]
async fn a_preload_active_is_required_alone_or_appended_after_the_blocks_node_options() {
    set_session_node_preload(Some(PRELOAD));
    assert_eq!(sandbox_env(&[])["NODE_OPTIONS"], r#"--require "/srv/orq/daemon/plugins/ts-rust/preload.cjs""#);
    assert_eq!(sandbox_env(&[("NODE_OPTIONS", "--no-warnings")])["NODE_OPTIONS"], format!("--no-warnings --require {}", json::quote(PRELOAD)));
    set_session_node_preload(None);
}

/// the Code and Shell guides name every variable a process can start with
#[rt::test]
async fn the_code_and_shell_guides_name_every_variable_a_process_can_start_with() {
    set_session_node_preload(Some(PRELOAD));
    let env = sandbox_env(&[]);
    set_session_node_preload(None);
    for r#type in [WorkflowNodeType::Code, WorkflowNodeType::Shell] {
        let guide = json::stringify(&WORKFLOW_BLOCK_GUIDES[&r#type]);
        let missing: Vec<_> = env.keys().filter(|name| !guide.contains(&format!("`{name}"))).collect();
        assert!(missing.is_empty(), "{type:?}: {missing:?}");
    }
}
