//! Port of apps/daemon/src/boxes/agent-ssh/authorized-keys.test.ts
use super::*;
use orq_api_5::api_pkg::agent_ssh_key_comment;

const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBzD8W4yHq2Jf2n4oTz3kYv1v7Q5r9qkJm8b6n1x0aBc";
const OTHER: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK9mQ2b7x1n0aBcD8W4yHq2Jf2n4oTz3kYv1v7Q5r9qk";

fn tag(thread_id: Option<&str>, box_id: &str) -> String {
    agent_ssh_key_comment(&AgentSshKeyTag { thread_id: thread_id.map(str::to_owned), box_id: box_id.to_owned() }).unwrap()
}
fn owner() -> String {
    [
        "# my laptop".to_owned(),
        format!("{OTHER} me@laptop"),
        String::new(),
        format!(r#"from="10.0.0.0/8",command="echo \"hi there\"" {OTHER} restricted key"#),
        "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ== orquester chat=someone-elses-format".to_owned(),
    ]
    .join("\n")
}
fn utc(date: &str) -> i64 {
    Date::parse(date).ms().unwrap()
}

/// "adding a chat's key appends one tagged line with its expiry and leaves every other line as it was"
#[rt::test]
async fn adding_a_key_appends_one_tagged_line() {
    let owner = owner();
    let line = authorized_key_line(KEY, &tag(Some("t-1"), "box-1"), Some(utc("2026-11-22T10:30:00Z"))).unwrap();
    // 14 hours past the deadline in UTC: sshd reads the timespec in the box's own zone.
    assert_eq!(line, format!(r#"expiry-time="202611230030" {KEY} orquester chat=t-1 box=box-1"#));
    let next = rewrite_authorized_keys(&format!("{owner}\n"), |_| false, std::slice::from_ref(&line));
    assert_eq!(next, format!("{owner}\n{line}\n"));
    // Adding it again replaces it rather than doubling it.
    let again = rewrite_authorized_keys(&next, |_| false, &[authorized_key_line(KEY, &tag(Some("t-1"), "box-1"), None).unwrap()]);
    assert_eq!(again, format!("{owner}\n{KEY} orquester chat=t-1 box=box-1\n"));
}

/// "removal by tag drops exactly the matching Orquester lines, options and quoted spaces included"
#[rt::test]
async fn removal_by_tag_drops_exactly_the_matching_lines() {
    let owner = owner();
    let mine = authorized_key_line(KEY, &tag(Some("t-1"), "box-1"), Some(utc("2026-01-01T00:00:00Z"))).unwrap();
    let machine = authorized_key_line(OTHER, &tag(None, "box-1"), None).unwrap();
    let other_box = format!(r#"no-pty,command="a b" {KEY} {}"#, tag(Some("t-1"), "box-2"));
    let content = format!("{owner}\n{mine}\n{other_box}\n{machine}");
    assert_eq!(agent_key_tag_of_line(&other_box).map(|tag| tag.box_id).as_deref(), Some("box-2"));
    let next = rewrite_authorized_keys(&content, |found| found.box_id == "box-1" && found.thread_id.as_deref() == Some("t-1"), &[]);
    assert_eq!(next, format!("{owner}\n{other_box}\n{machine}\n"));
    // Nothing to drop: the file is returned byte for byte (no newline added).
    assert_eq!(rewrite_authorized_keys(&owner, |_| true, &[]), owner);
}
