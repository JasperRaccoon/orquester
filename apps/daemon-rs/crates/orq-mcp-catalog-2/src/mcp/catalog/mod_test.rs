//! There is no TS test beside `catalog/index.ts` (`registry.test.ts` measures what the clients list); these hold the order every
//! client is listed and what the TS module refuses while it loads.
use super::*;
use orq_mcp_catalog_1::mcp::catalog::contract::{OrquesterTool, READ_ONLY, ScopeClaim, Tier, ToolArgs, ToolResultKind, ToolSpec, define_tool};
use serde_json::{Map, Value};

const EVERYWHERE: &str = "
    list_projects list_agents list_conversations list_sessions get_session read_transcript get_turn_diff update_session control_session
    fork_session merge_back_session search_sessions create_session send_message read_tool_output respond_to_request wait_for_session
    get_usage notify_user read_file get_git_state list_todos update_todos list_saved_prompts update_saved_prompts
    list_workflow_block_types list_workflows get_workflow create_workflow update_workflow delete_workflow preview_expression run_workflow
    get_workflow_runs cancel_workflow_run decide_workflow_gate list_workflow_gates list_workflow_secrets set_workflow_secret
    get_agent_profile edit_agent_profile get_desktops control_desktop desktop_action";
const VISUALS: &str = "html_preview html_render show_image request_secret";
const CHAT_ONLY: &str = "
    push_secret_files list_secrets run_with_secrets get_secret_run cancel_secret_run create_box list_boxes box_exec box_exec_output
    box_upload box_download box_forward_port destroy_box box_lend_accounts box_return_accounts knowledge_search knowledge_get
    knowledge_save knowledge_update knowledge_delete knowledge_merge knowledge_collections knowledge_insights knowledge_worker_next_task
    knowledge_worker_submit list_devices open_device device_action device_install device_forward_port close_device generate_image
    list_machines wake_machine report_step_result share_preview unshare_preview";

fn named(name: &str) -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: name.into(),
        title: String::new(),
        description: String::new(),
        input: Default::default(),
        audiences: vec![Audience::Chat],
        toolset: catalog()[0].toolset,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    define_tool(OrquesterTool::<ToolArgs>::new(spec, |_, _| async { Ok(ScopeClaim::default()) }, |_, _| async { Ok(Map::<String, Value>::new()) }))
}

#[test]
fn each_audience_is_listed_its_tools_in_catalog_order() {
    let names = |tools: &[AnyOrquesterTool]| tools.iter().map(|tool| tool.name.clone()).collect::<Vec<_>>().join(" ");
    let words = |lists: &[&str]| lists.iter().flat_map(|list| list.split_whitespace()).collect::<Vec<_>>().join(" ");
    let every = words(&[EVERYWHERE, VISUALS, "secret_files_status", CHAT_ONLY]);
    assert_eq!(names(&catalog()), every);
    assert_eq!(names(&catalog_for(Audience::Chat)), every);
    assert_eq!(names(&catalog_for(Audience::External)), words(&[EVERYWHERE, "secret_files_status"]));
}

#[test]
fn a_tool_is_found_by_name_only_for_an_audience_it_is_served_to() {
    let found = |name, audience| tool_by_name(name, audience).map(|tool| tool.name.clone());
    assert_eq!(found("create_box", None).as_deref(), Some("create_box"));
    assert_eq!(found("create_box", Some(Audience::Chat)).as_deref(), Some("create_box"));
    assert_eq!(found("create_box", Some(Audience::External)), None);
    assert_eq!(found("list_projects", Some(Audience::External)).as_deref(), Some("list_projects"));
    assert_eq!(found("toString", None), None);
}

#[test]
#[should_panic(expected = "catalog: duplicate tool name list_things")]
fn a_name_two_families_share_is_refused() {
    build_catalog(&[Rc::new([named("list_things")]), Rc::new([named("list_things")])]);
}

#[test]
#[should_panic(expected = r#"catalog: bad tool name "list_things\n""#)]
fn a_name_outside_the_pattern_is_refused() {
    build_catalog(&[Rc::new([named("list_things\n")])]);
}
