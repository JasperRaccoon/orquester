//! Port of apps/daemon/src/agent-host/support/code-stamp.test.ts (see NOT_PORTED.md)
use super::*;

/// "stamps this checkout's agent host" (here: the running executable)
#[test]
fn stamps_the_running_agent_host() {
    let stamp = read_code_stamp();
    assert_eq!(stamp, Some(crypto::sha256_hex(fs::read_file(&rt::process::exec_path()).unwrap())));
    assert_eq!(read_code_stamp(), stamp);
}
