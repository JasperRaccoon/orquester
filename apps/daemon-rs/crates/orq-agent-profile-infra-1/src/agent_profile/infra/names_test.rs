//! Port of apps/daemon/src/agent-profile/infra/names.test.ts
use super::assert_safe_segment;
use crate::agent_profile::errors::AgentProfileError;
use orq_api_5::api_pkg::AgentProfileErrorCode;

/// assertSafeSegment refuses separators, NUL, .., leading dots and empty
#[rt::test]
async fn assert_safe_segment_refuses_separators_nul_dots_and_empty() {
    let code = |name: &str| assert_safe_segment(name).err().map(|error| error.downcast_ref::<AgentProfileError>().expect("an AgentProfileError").code);
    for ok in ["review", "my-skill", "a.b", "x_y", "CAPS"] {
        assert_eq!(code(ok), None, "{ok}");
    }
    for bad in ["", "a/b", "a\\b", "a\0b", "..", "a..b", ".hidden", "."] {
        assert_eq!(code(bad), Some(AgentProfileErrorCode::InvalidName), "{bad:?}");
    }
}
