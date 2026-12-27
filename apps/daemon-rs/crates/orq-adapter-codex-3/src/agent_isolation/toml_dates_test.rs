//! What `structuredClone` makes of a config's TOML dates, checked against Node: `@decimalturn/toml-patch`'s date classes become plain
//! `Date`s. The configs' own tests are in orq-agent-profile-adapters-4.
use super::super::grok::{GrokProfileConfigInput, render_grok_profile_config_toml};
use super::{codex_runtime_config, grok_runtime_config};
use toml_patch::{parse, stringify};

/// The answer of `stringify(without(parse(text)))` in Node.
#[test]
fn carried_over_dates_are_written_as_instants() {
    let text = "day = 1979-05-27\nclock = 07:32:00\nlocal = 1979-05-27T07:32:00\noffset = 1979-05-27T07:32:00+02:00\nlist = [ 1979-05-27 ]\nbig = 12345678901234567890\n";
    let expected = "day = 1979-05-27T00:00:00.000Z\nclock = 0000-01-01T07:32:00.000Z\nlocal = 1979-05-27T07:32:00.000Z\noffset = 1979-05-27T05:32:00.000Z\nlist = [ 1979-05-27T00:00:00.000Z ]\nbig = 12345678901234567890\n";
    let config = parse(text).unwrap();
    assert_eq!(stringify(&codex_runtime_config(&config)).unwrap(), expected);
    assert_eq!(stringify(&grok_runtime_config(&config)).unwrap(), expected);
}

#[test]
fn a_date_of_an_mcp_server_is_written_as_an_instant() {
    let mcp_servers = parse("[docs]\nsince = 1979-05-27\n").unwrap();
    let text = render_grok_profile_config_toml(&GrokProfileConfigInput { mcp_servers, ..Default::default() }).unwrap();
    assert!(text.contains("since = 1979-05-27T00:00:00.000Z"), "{text}");
}
