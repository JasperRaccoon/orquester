//! Port of apps/daemon/src/boxes/agent-ssh/ssh-files.test.ts
use super::*;

const OWNER: &str = "# mine\nHost github.com\n  IdentityFile ~/.ssh/work\n\nHost *\n  ServerAliveInterval 60\n";

/// "the Include line goes first (before any Host block) and comes out again leaving the owner's bytes"
#[rt::test]
async fn the_include_line_goes_first_and_comes_out_again() {
    let added = with_include_line(OWNER);
    assert_eq!(added, format!("{SSH_CONFIG_INCLUDE_LINE}\n{OWNER}"));
    assert_eq!(with_include_line(&added), added);
    assert_eq!(without_include_line(&added), OWNER);
    assert_eq!(without_include_line(OWNER), OWNER);
    // One the owner moved under a Host block applies only there: it moves back to the top.
    let lower = format!("Host a\n  User b\n{SSH_CONFIG_INCLUDE_LINE}\n");
    assert_eq!(with_include_line(&lower), format!("{SSH_CONFIG_INCLUDE_LINE}\nHost a\n  User b\n"));
    assert_eq!(with_include_line(""), format!("{SSH_CONFIG_INCLUDE_LINE}\n"));
}
