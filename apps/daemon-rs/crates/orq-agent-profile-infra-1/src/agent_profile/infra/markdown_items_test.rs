//! Port of apps/daemon/src/agent-profile/infra/markdown-items.test.ts
use super::{MarkdownItemDraft, MarkdownWriteOptions, ScanCommandsOptions, read_skill_files, scan_commands, scan_skills, write_skill};
use crate::agent_profile::infra::backups::{ProfileBackups, ProfileBackupsOptions};
use crate::agent_profile::infra::frontmatter::Frontmatter;
use rt::fs::{self, MkdirOptions};
use rt::testing::temp_dir;
use std::rc::Rc;

/// scanSkills lists skill dirs, follows and marks symlinks, tolerates broken ones
#[rt::test]
async fn scan_skills_lists_skill_dirs_follows_and_marks_symlinks_tolerates_broken_ones() {
    let root = temp_dir("orquester-profile-md-");
    let skills = root.join("skills");
    root.write("skills/review/SKILL.md", "---\nname: review\ndescription: '  Review it  '\n---\nbody");
    root.write("skills/bad-yaml/SKILL.md", "---\nname: [oops\n---\n");
    root.write("skills/no-skill-file/README.md", "not a skill");
    root.write("skills/.system/builtin/SKILL.md", "---\nname: builtin\n---\n");
    root.write("skills/.hidden-skill/SKILL.md", "---\nname: hidden\n---\n");
    root.write("skills/stray.md", "a file, not a skill");
    root.write("shared/brainstorming/SKILL.md", "---\ndescription: Shared\n---\n");
    fs::symlink(&root.join("shared/brainstorming"), &root.join("skills/brainstorming")).await.unwrap();
    fs::symlink(&root.join("shared/gone"), &root.join("skills/dangling")).await.unwrap();
    fs::mkdir(&root.join("skills/dir-skill-file/SKILL.md"), MkdirOptions::RECURSIVE).await.unwrap();

    let found = scan_skills(&skills).await.unwrap();
    assert_eq!(
        found.iter().map(|s| (s.name.as_str(), s.is_symlink, s.description.as_deref(), s.error.is_some())).collect::<Vec<_>>(),
        [
            ("bad-yaml", false, None, true),
            ("brainstorming", true, Some("Shared"), false),
            ("dangling", true, None, true),
            ("dir-skill-file", false, None, true),
            ("review", false, Some("Review it"), false),
        ]
    );
    let review = &found[4];
    assert_eq!(review.dir, root.join("skills/review"));
    assert_eq!(review.skill_file, root.join("skills/review/SKILL.md"));
    let frontmatter: Frontmatter = [("name", "review"), ("description", "  Review it  ")].into_iter().map(|(k, v)| (k.to_owned(), v.into())).collect();
    assert_eq!(review.frontmatter, frontmatter);
    assert!(found[0].error.as_ref().unwrap().contains("Invalid YAML"));
    assert!(found[2].error.as_ref().unwrap().contains("Broken symlink"));

    assert_eq!(scan_skills(&root.join("missing")).await.unwrap(), []);
    assert_eq!(scan_skills(&root.join("skills/stray.md")).await.unwrap(), []);
}

/// scanCommands lists .md files, one folder level when nested
#[rt::test]
async fn scan_commands_lists_md_files_one_folder_level_when_nested() {
    let root = temp_dir("orquester-profile-md-");
    let commands = root.join("commands");
    root.write("commands/review.md", "---\ndescription: Review\n---\nbody");
    root.write("commands/plain.md", "no frontmatter");
    root.write("commands/broken.md", "---\n: : :\n  - [\n---\n");
    root.write("commands/notes.txt", "ignored");
    root.write("commands/.hidden.md", "ignored");
    root.write("commands/git/pr.md", "---\ndescription: Open a PR\n---\n");
    root.write("commands/git/deep/too-deep.md", "ignored");
    root.write("elsewhere/linked.md", "---\ndescription: Linked\n---\n");
    fs::symlink(&root.join("elsewhere/linked.md"), &root.join("commands/linked.md")).await.unwrap();
    fs::symlink(&root.join("elsewhere/missing.md"), &root.join("commands/dangling.md")).await.unwrap();

    let flat = scan_commands(&commands, ScanCommandsOptions { nested: false }).await.unwrap();
    assert_eq!(
        flat.iter().map(|c| (c.name.as_str(), c.description.as_deref(), c.is_symlink, c.error.is_some())).collect::<Vec<_>>(),
        [
            ("broken", None, false, true),
            ("dangling", None, true, true),
            ("linked", Some("Linked"), true, false),
            ("plain", None, false, false),
            ("review", Some("Review"), false, false),
        ]
    );
    let nested = scan_commands(&commands, ScanCommandsOptions { nested: true }).await.unwrap();
    let names: Vec<_> = nested.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["broken", "dangling", "git/pr", "linked", "plain", "review"]);
    assert_eq!(nested[2].file, root.join("commands/git/pr.md"));
    assert_eq!(scan_commands(&root.join("missing"), ScanCommandsOptions { nested: true }).await.unwrap(), []);
}

/// readSkillFiles lists the other files, skipping node_modules and .git, never following links
#[rt::test]
async fn read_skill_files_lists_the_other_files_never_following_links() {
    let root = temp_dir("orquester-profile-md-");
    root.write("skill/SKILL.md", "s");
    root.write("skill/scripts/run.sh", "x");
    root.write("skill/refs/SKILL.md", "a nested SKILL.md is just a file");
    root.write("skill/node_modules/dep/index.js", "x");
    root.write("skill/.git/HEAD", "x");
    root.write("outside/secret", "x");
    fs::symlink(&root.join("outside"), &root.join("skill/linked-dir")).await.unwrap();

    assert_eq!(read_skill_files(&root.join("skill")).await.unwrap(), ["linked-dir", "refs/SKILL.md", "scripts/run.sh"]);
}

/// writeSkill refuses to merge into a broken file without changing its bytes
#[rt::test]
async fn write_skill_refuses_to_merge_into_a_broken_file_without_changing_its_bytes() {
    let root = temp_dir("orquester-profile-md-");
    let file = root.write("skills/broken/SKILL.md", "---\nname: [\n---\n");
    let backups = Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: root.join("backups"), now: None }));
    let draft = MarkdownItemDraft { name: "broken".to_owned(), ..Default::default() };
    let error = write_skill(&root.join("skills"), draft, &MarkdownWriteOptions::new(backups, "claude")).await.unwrap_err();
    assert_eq!(error.code(), Some("CONFIG_UNREADABLE"));
    assert_eq!(fs::read_file_to_string(&file).await.unwrap(), "---\nname: [\n---\n", "left untouched");
}
