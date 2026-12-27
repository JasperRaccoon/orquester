//! What other crates write through the facade, without depending on rt-core or serde themselves.
rt::string_enum! { pub enum Mode { Plan = "plan" } }
#[rt::test(paused)]
async fn macros_and_runtime_work_through_rt() {
    assert_eq!(rt::json::stringify(&Mode::Plan).to_string(), "\"plan\"");
    rt::time::sleep(5).await;
}
