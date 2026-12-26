use super::*;

const HOST_PRELOAD: &str = "/appdir/daemon/plugins/ts-rust/preload.cjs";

/// the host: no preload leaves NODE_OPTIONS as it is; one is appended once, after the existing value
#[test]
fn the_preload_is_appended_once_after_the_existing_value() {
    set_session_node_preload(None);
    assert_eq!(session_node_preload(), None);
    assert_eq!(session_node_options(None), None);
    assert_eq!(session_node_options(Some(" --no-warnings ")).as_deref(), Some(" --no-warnings "), "untouched, not even trimmed");

    set_session_node_preload(Some(HOST_PRELOAD));
    assert_eq!(session_node_preload().as_deref(), Some(HOST_PRELOAD));
    assert_eq!(session_node_options(None).as_deref(), Some("--require \"/appdir/daemon/plugins/ts-rust/preload.cjs\""));
    assert_eq!(
        session_node_options(Some("--no-warnings")).as_deref(),
        Some("--no-warnings --require \"/appdir/daemon/plugins/ts-rust/preload.cjs\"")
    );
    set_session_node_preload(None);
}
