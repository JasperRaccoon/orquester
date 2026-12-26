//! Port of apps/daemon/src/providers/credential-line.test.ts
use super::{CredentialSpec, build_credential_file_line};

fn line(host: &str, username: &str, token: &str) -> String {
    build_credential_file_line(&CredentialSpec { host: host.into(), username: username.into() }, token)
}

/// encodes reserved characters in username and token
#[test]
fn encodes_reserved_characters() {
    assert_eq!(
        line("bitbucket.org", "x-bitbucket-api-token-auth", "AT+A/T=T"),
        "https://x-bitbucket-api-token-auth:AT%2BA%2FT%3DT@bitbucket.org\n"
    );
}

/// keeps a DC port in the host
#[test]
fn keeps_a_dc_port() {
    assert_eq!(line("bb.corp.com:8443", "jdoe", "tok"), "https://jdoe:tok@bb.corp.com:8443\n");
}
