//! Port of apps/daemon/src/agent-profile/infra/backups.test.ts
use super::{ProfileBackups, ProfileBackupsOptions};
use rt::date::{Date, utc};
use rt::fs::{self, MkdirOptions};
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;
use std::rc::Rc;

fn scratch() -> TempDir {
    temp_dir("orquester-profile-backups-")
}

fn backups(root: &TempDir, now: Rc<dyn Fn() -> Date>) -> ProfileBackups {
    ProfileBackups::new(ProfileBackupsOptions { dir: root.join("backups"), now: Some(now) })
}

/// A clock that ticks one second per call.
fn ticking() -> Rc<dyn Fn() -> Date> {
    let n = Cell::new(0);
    Rc::new(move || Date::from_ms(utc(2026, 8, 28, 10, 0, n.replace(n.get() + 1), 0)))
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}

async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

/// save copies a file with its mode, and answers null for a missing path
#[rt::test]
async fn save_copies_a_file_with_its_mode_and_answers_none_for_a_missing_path() {
    let root = scratch();
    let backups = backups(&root, ticking());
    let file = root.write("claude.json", "{\"a\":1}\n");
    fs::chmod(&file, 0o600).await.unwrap();

    let saved = backups.save("claude", &file).await.unwrap().unwrap();
    assert_eq!(read(&saved).await, "{\"a\":1}\n");
    assert_eq!(mode(&saved).await, 0o600);
    assert_eq!(mode(&root.join("backups/claude")).await, 0o700);

    assert_eq!(backups.save("claude", &root.join("missing.json")).await.unwrap(), None);
    assert_eq!(backups.save("../x", &file).await.unwrap_err().code(), Some("INVALID_NAME"));
}

/// save copies a directory tree, keeping inner symlinks as symlinks
#[rt::test]
async fn save_copies_a_directory_tree_keeping_inner_symlinks() {
    let root = scratch();
    let backups = backups(&root, ticking());
    let skill = root.join("skills/review");
    fs::mkdir(&format!("{skill}/refs"), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(&format!("{skill}/SKILL.md"), "---\nname: review\n---\n").await.unwrap();
    fs::write_file(&format!("{skill}/refs/a.md"), "A").await.unwrap();
    fs::symlink("/etc/hostname", &format!("{skill}/link")).await.unwrap();

    let saved = backups.save("claude", &skill).await.unwrap().unwrap();
    assert_eq!(read(&format!("{saved}/SKILL.md")).await, "---\nname: review\n---\n");
    assert_eq!(read(&format!("{saved}/refs/a.md")).await, "A");
    assert!(fs::lstat(&format!("{saved}/link")).await.unwrap().is_symbolic_link());
    assert_eq!(fs::readlink(&format!("{saved}/link")).await.unwrap(), "/etc/hostname");
}

/// the ring keeps the newest 50 entries per agent
#[rt::test]
async fn the_ring_keeps_the_newest_50_entries_per_agent() {
    let root = scratch();
    let backups = backups(&root, ticking());
    let file = root.join("settings.json");
    for i in 0..52 {
        fs::write_file(&file, format!("v{i}")).await.unwrap();
        backups.save("claude", &file).await.unwrap();
    }
    fs::write_file(&file, "codex").await.unwrap();
    backups.save("codex", &file).await.unwrap();

    let mut kept = fs::readdir(&root.join("backups/claude")).await.unwrap();
    kept.sort();
    assert_eq!(kept.len(), 50);
    let mut texts = Vec::new();
    for name in &kept {
        texts.push(read(&root.join(&format!("backups/claude/{name}"))).await);
    }
    assert_eq!(texts, (2..52).map(|i| format!("v{i}")).collect::<Vec<_>>(), "oldest pruned first");
    assert_eq!(fs::readdir(&root.join("backups/codex")).await.unwrap().len(), 1, "another agent's ring is separate");
}

/// two saves in one millisecond both survive, in order
#[rt::test]
async fn two_saves_in_one_millisecond_both_survive_in_order() {
    let root = scratch();
    let backups = backups(&root, Rc::new(|| Date::from_ms(utc(2026, 8, 28, 0, 0, 0, 0))));
    let file = root.write("a.md", "one");
    backups.save("claude", &file).await.unwrap();
    fs::write_file(&file, "two").await.unwrap();
    backups.save("claude", &file).await.unwrap();
    let mut names = fs::readdir(&root.join("backups/claude")).await.unwrap();
    names.sort();
    assert_eq!(names, ["20260928T000000000Z-a.md", "20260928T000000000Z~2-a.md"]);
    assert_eq!(read(&root.join(&format!("backups/claude/{}", names[0]))).await, "one");
    assert_eq!(read(&root.join(&format!("backups/claude/{}", names[1]))).await, "two");
}
