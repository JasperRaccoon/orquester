//! Port of apps/daemon/src/agent-profile/infra/fs-write.test.ts
use super::{
    ProfileWriteOptions, ProfileWriteResult, RemovedProfilePath, remove_profile_path, resolve_write_target, write_profile_file,
    write_profile_file_verified,
};
use crate::agent_profile::infra::backups::{ProfileBackups, ProfileBackupsOptions};
use crate::agent_profile::infra::tree::{CopyResult, CopyTreeOptions, PathKind, copy_tree, path_kind};
use rt::date::{Date, utc};
use rt::fs::{self, MkdirOptions};
use rt::path;
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;
use std::rc::Rc;

/// A scratch directory at its real path, and the write options of a ring in it.
struct Scratch {
    _dir: TempDir,
    root: String,
    opts: ProfileWriteOptions,
}
impl Scratch {
    async fn new() -> Self {
        let dir = temp_dir("orquester-profile-write-");
        let root = fs::realpath(&dir).await.unwrap();
        let n = Cell::new(0);
        let now: Rc<dyn Fn() -> Date> = Rc::new(move || Date::from_ms(utc(2026, 8, 28, 0, 0, n.replace(n.get() + 1), 0)));
        let backups = ProfileBackups::new(ProfileBackupsOptions { dir: path::join(&[&root, "backups"]), now: Some(now) });
        Self { _dir: dir, root, opts: ProfileWriteOptions::new(Rc::new(backups), "claude") }
    }
    fn join(&self, relative: &str) -> String {
        path::join(&[&self.root, relative])
    }
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}
async fn is_link(path: &str) -> bool {
    fs::lstat(path).await.unwrap().is_symbolic_link()
}
async fn mkdir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).await.unwrap();
}
async fn put(path: &str, text: &str) {
    fs::write_file(path, text).await.unwrap();
}

/// a new file gets the default mode, parents are created, no backup is taken
#[rt::test]
async fn a_new_file_gets_the_default_mode_parents_are_created_no_backup_is_taken() {
    let s = Scratch::new().await;
    let target = s.join("home/.claude/commands/git/pr.md");
    let result = write_profile_file(&target, "hello", &s.opts).await.unwrap();
    assert_eq!(result, ProfileWriteResult { path: target.clone(), backup: None });
    assert_eq!(read(&target).await, "hello");
    assert_eq!(mode(&target).await, 0o644);

    let secret = s.join("home/secret.json");
    write_profile_file(&secret, "{}", &s.opts.clone().with_default_mode(0o600)).await.unwrap();
    assert_eq!(mode(&secret).await, 0o600);
}

/// an existing file keeps its mode and its previous version is backed up
#[rt::test]
async fn an_existing_file_keeps_its_mode_and_its_previous_version_is_backed_up() {
    let s = Scratch::new().await;
    let target = s.join(".claude.json");
    put(&target, "v1").await;
    fs::chmod(&target, 0o600).await.unwrap();
    let result = write_profile_file(&target, "v2", &s.opts).await.unwrap();
    assert_eq!(read(&target).await, "v2");
    assert_eq!(mode(&target).await, 0o600, "0600 stays 0600");
    assert_eq!(read(&result.backup.unwrap()).await, "v1");
    // No temp file is left beside it.
    let left: Vec<_> = fs::readdir(&s.root).await.unwrap().into_iter().filter(|name| name.contains(".tmp")).collect();
    assert_eq!(left, [""; 0]);
}

/// writing through a symlink updates the target and keeps the link
#[rt::test]
async fn writing_through_a_symlink_updates_the_target_and_keeps_the_link() {
    let s = Scratch::new().await;
    mkdir(&s.join("dotfiles")).await;
    mkdir(&s.join("home")).await;
    let real = s.join("dotfiles/settings.json");
    let link = s.join("home/settings.json");
    put(&real, "old").await;
    fs::chmod(&real, 0o640).await.unwrap();
    fs::symlink(&real, &link).await.unwrap();

    let result = write_profile_file(&link, "new", &s.opts).await.unwrap();
    assert_eq!(result.path, real);
    assert!(is_link(&link).await, "the link is still a link");
    assert_eq!(fs::readlink(&link).await.unwrap(), real);
    assert_eq!(read(&real).await, "new");
    assert_eq!(mode(&real).await, 0o640);
    assert_eq!(read(&result.backup.unwrap()).await, "old");
}

/// a write through a symlinked parent directory lands in the real directory
#[rt::test]
async fn a_write_through_a_symlinked_parent_directory_lands_in_the_real_directory() {
    let s = Scratch::new().await;
    mkdir(&s.join("shared/skills")).await;
    mkdir(&s.join("home")).await;
    fs::symlink(&s.join("shared/skills"), &s.join("home/skills")).await.unwrap();
    let result = write_profile_file(&s.join("home/skills/x/SKILL.md"), "s", &s.opts).await.unwrap();
    assert_eq!(result.path, s.join("shared/skills/x/SKILL.md"));
    assert_eq!(read(&result.path).await, "s");
    assert!(is_link(&s.join("home/skills")).await);
}

/// a dangling symlink is followed to the file it names, which is created
#[rt::test]
async fn a_dangling_symlink_is_followed_to_the_file_it_names_which_is_created() {
    let s = Scratch::new().await;
    mkdir(&s.join("home")).await;
    let real = s.join("system/CLAUDE.md");
    let link = s.join("home/CLAUDE.md");
    fs::symlink("../system/CLAUDE.md", &link).await.unwrap();
    assert_eq!(resolve_write_target(&link).await.unwrap(), real);
    write_profile_file(&link, "hi", &s.opts).await.unwrap();
    assert_eq!(read(&real).await, "hi");
    assert!(is_link(&link).await);
    assert_eq!(read(&link).await, "hi");
}

/// a symlink loop is refused
#[rt::test]
async fn a_symlink_loop_is_refused() {
    let s = Scratch::new().await;
    fs::symlink(&s.join("b"), &s.join("a")).await.unwrap();
    fs::symlink(&s.join("a"), &s.join("b")).await.unwrap();
    assert_eq!(write_profile_file(&s.join("a"), "x", &s.opts).await.unwrap_err().code(), Some("ELOOP"));
}

/// writing onto a directory is refused
#[rt::test]
async fn writing_onto_a_directory_is_refused() {
    let s = Scratch::new().await;
    mkdir(&s.join("dir")).await;
    assert_eq!(write_profile_file(&s.join("dir"), "x", &s.opts).await.unwrap_err().code(), Some("INVALID_REQUEST"));
}

/// a verified write that no longer parses is rolled back from its backup
#[rt::test]
async fn a_verified_write_that_no_longer_parses_is_rolled_back_from_its_backup() {
    let s = Scratch::new().await;
    let target = s.join("config.json");
    put(&target, "{\"ok\":true}").await;
    fs::chmod(&target, 0o600).await.unwrap();
    let opts = s.opts.verified(|text| rt::json::parse(text).map(drop));

    let error = write_profile_file_verified(&target, "{broken", &opts).await.unwrap_err();
    assert_eq!(error.code(), Some("WRITE_VERIFY_FAILED"));
    assert!(error.message().contains("config.json"), "{error}");
    assert_eq!(read(&target).await, "{\"ok\":true}");
    assert_eq!(mode(&target).await, 0o600);

    let ok = write_profile_file_verified(&target, "{\"ok\":false}", &opts).await.unwrap();
    assert_eq!(read(&ok.path).await, "{\"ok\":false}");
}

/// a verified write of a NEW file that fails removes it again
#[rt::test]
async fn a_verified_write_of_a_new_file_that_fails_removes_it_again() {
    let s = Scratch::new().await;
    let target = s.join("new.json");
    let opts = s.opts.verified(|_| Err(rt::Error::new("bad")));
    let error = write_profile_file_verified(&target, "nope", &opts).await.unwrap_err();
    assert_eq!(error.code(), Some("WRITE_VERIFY_FAILED"));
    assert_eq!(path_kind(&target).await.unwrap(), None);
}

/// Not in the TS suite: the error says when the previous version could not be put back either.
#[rt::test]
async fn a_failed_rollback_is_named_in_the_error() {
    let s = Scratch::new().await;
    let target = s.join("cfg");
    put(&target, "v1").await;
    let backups = s.join("backups/claude");
    let removed = backups.clone();
    let opts = s.opts.verified(move |_| {
        fs::sync::rm(&removed, fs::RmOptions::RECURSIVE_FORCE)?;
        Err(rt::Error::new("bad"))
    });
    let error = write_profile_file_verified(&target, "v2", &opts).await.unwrap_err();
    assert_eq!(
        error.message(),
        format!(
            "{target} no longer parsed after the write and was restored (bad; putting the previous version back also failed: Backup {backups}/20260928T000000000Z-cfg no longer exists.)."
        )
    );
}

/// removeProfilePath backs up and deletes files and trees; a symlink loses only the link
#[rt::test]
async fn remove_profile_path_backs_up_and_deletes_files_and_trees_a_symlink_loses_only_the_link() {
    let s = Scratch::new().await;
    let file = s.join("cmd.md");
    put(&file, "c").await;
    let removed_file = remove_profile_path(&file, &s.opts).await.unwrap();
    assert!(removed_file.removed);
    assert_eq!(path_kind(&file).await.unwrap(), None);
    assert_eq!(read(&removed_file.backup.unwrap()).await, "c");

    let dir = s.join("skills/one");
    mkdir(&dir).await;
    put(&s.join("skills/one/SKILL.md"), "s").await;
    let removed_dir = remove_profile_path(&dir, &s.opts).await.unwrap();
    assert_eq!(path_kind(&dir).await.unwrap(), None);
    assert_eq!(read(&path::join(&[&removed_dir.backup.unwrap(), "SKILL.md"])).await, "s");

    let shared = s.join("shared-skill");
    mkdir(&shared).await;
    put(&s.join("shared-skill/SKILL.md"), "keep me").await;
    let link = s.join("skills/linked");
    fs::symlink(&shared, &link).await.unwrap();
    let removed_link = remove_profile_path(&link, &s.opts).await.unwrap();
    assert_eq!(path_kind(&link).await.unwrap(), None);
    assert_eq!(read(&s.join("shared-skill/SKILL.md")).await, "keep me", "the target is untouched");
    assert_eq!(path_kind(&removed_link.backup.unwrap()).await.unwrap(), Some(PathKind::Symlink));

    assert_eq!(remove_profile_path(&s.join("nothing"), &s.opts).await.unwrap(), RemovedProfilePath { removed: false, backup: None });
}

/// copyTree follows the root, refuses or skips inner symlinks
#[rt::test]
async fn copy_tree_follows_the_root_refuses_or_skips_inner_symlinks() {
    const REFUSE: CopyTreeOptions = CopyTreeOptions { refuse_symlinks: true };
    const SKIP: CopyTreeOptions = CopyTreeOptions { refuse_symlinks: false };
    let s = Scratch::new().await;
    let src = s.join("repo/skill");
    mkdir(&s.join("repo/skill/scripts")).await;
    put(&s.join("repo/skill/SKILL.md"), "s").await;
    put(&s.join("repo/skill/scripts/run.sh"), "#!/bin/sh\n").await;
    fs::chmod(&s.join("repo/skill/scripts/run.sh"), 0o755).await.unwrap();
    fs::symlink(&src, &s.join("linked-skill")).await.unwrap();

    // The root may be a symlink; without inner links everything is copied, modes kept.
    let plain = copy_tree(&s.join("linked-skill"), &s.join("out/plain"), REFUSE).await.unwrap();
    assert_eq!(plain, CopyResult { skipped: vec![] });
    assert_eq!(read(&s.join("out/plain/SKILL.md")).await, "s");
    assert_eq!(mode(&s.join("out/plain/scripts/run.sh")).await, 0o755);

    fs::symlink("/etc/passwd", &s.join("repo/skill/scripts/evil")).await.unwrap();
    let error = copy_tree(&src, &s.join("out/refused"), REFUSE).await.unwrap_err();
    assert_eq!(error.code(), Some("IMPORT_FAILED"));
    assert!(error.message().contains("scripts/evil"), "{error}");
    assert_eq!(path_kind(&s.join("out/refused")).await.unwrap(), None, "nothing left behind");

    let skipped = copy_tree(&src, &s.join("out/skipped"), SKIP).await.unwrap();
    assert_eq!(skipped, CopyResult { skipped: vec!["scripts/evil".to_owned()] });
    assert_eq!(path_kind(&s.join("out/skipped/scripts/evil")).await.unwrap(), None);

    // An existing destination is never merged into.
    assert_eq!(copy_tree(&src, &s.join("out/skipped"), SKIP).await.unwrap_err().code(), Some("EEXIST"));
    assert_eq!(read(&s.join("out/skipped/SKILL.md")).await, "s");
}
