//! Port of apps/daemon/src/known-hosts.test.ts
use super::*;
use std::collections::HashSet;

const OFFLINE: EnsureKnownHostsOptions = EnsureKnownHostsOptions { refresh: Some(false) };

/// "seeds once, idempotently, preserving TOFU-appended entries"
#[rt::test]
async fn seeds_once_preserving_tofu_entries() {
    const TOFU: &str = "[bb.corp.com]:7999 ssh-ed25519 AAAAtofu";
    let dir = rt::testing::temp_dir("orq-kh-");
    let path = ensure_known_hosts(&dir, OFFLINE).await.unwrap();
    ensure_known_hosts(&dir, OFFLINE).await.unwrap(); // the second call must not duplicate
    let seeded = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{seeded}{TOFU}\n")).unwrap();
    ensure_known_hosts(&dir, OFFLINE).await.unwrap(); // must keep the TOFU line
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<_> = text.trim().split('\n').collect();
    assert_eq!(lines.iter().collect::<HashSet<_>>().len(), lines.len(), "repeated seeding adds no duplicate trust entries");
    assert!(text.contains(TOFU));
}

/// "every pinned line covers BOTH bitbucket.org and ssh.bitbucket.org": all Cloud SSH traffic targets ssh.bitbucket.org, so a
/// bitbucket.org-only pin would never apply.
#[rt::test]
async fn every_pinned_line_covers_both_hosts() {
    let dir = rt::testing::temp_dir("orq-kh-");
    let text = std::fs::read_to_string(ensure_known_hosts(&dir, OFFLINE).await.unwrap()).unwrap();
    let lines: Vec<_> = text.trim().split('\n').collect();
    assert!(lines.iter().any(|line| line.contains("ssh-ed25519")));
    for line in lines {
        let hosts: Vec<_> = line.split(' ').next().unwrap().split(',').collect();
        assert!(hosts.contains(&"bitbucket.org"), "missing bitbucket.org in: {line}");
        assert!(hosts.contains(&"ssh.bitbucket.org"), "missing ssh.bitbucket.org in: {line}");
    }
}

/// "parseKnownHostsDocument keeps only well-formed bitbucket lines, normalized + deduped"
#[test]
fn parse_keeps_only_well_formed_bitbucket_lines() {
    const KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIIazEu89wgQZ4bqs3d63QSMzYVa0MuJ2e2gKTKqu+UUO";
    let doc = [
        "# Bitbucket host keys".to_owned(),
        format!("bitbucket.org ssh-ed25519 {KEY}"),
        format!("ssh.bitbucket.org ssh-ed25519 {KEY}"), // same key, other host: one entry
        format!("evil.example.com ssh-ed25519 {}A", &KEY[..KEY.len() - 1]), // foreign host: dropped
        format!("bitbucket.org totally-not-a-key-type {KEY}"),
        "bitbucket.org ssh-rsa short".to_owned(),
        "<html>garbage</html>".to_owned(),
        String::new(),
    ]
    .join("\n");
    assert_eq!(parse_known_hosts_document(&doc), [format!("bitbucket.org,ssh.bitbucket.org ssh-ed25519 {KEY}")]);
}
