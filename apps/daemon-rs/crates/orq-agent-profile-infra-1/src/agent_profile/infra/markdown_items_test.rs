//! Port of apps/daemon/src/agent-profile/infra/markdown-items.test.ts
use super::{
    MarkdownItemDraft, MarkdownWriteOptions, ScanCommandsOptions, read_skill_files, scan_commands, scan_skills, write_command, write_skill,
};
use crate::agent_profile::infra::backups::{ProfileBackups, ProfileBackupsOptions};
use crate::agent_profile::infra::frontmatter::{Frontmatter, FrontmatterYaml};
use orq_api_5::api_pkg::MarkdownDocumentDraft;
use rt::fs::{self, MkdirOptions};
use rt::testing::{TempDir, temp_dir};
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
    // A name no file system takes: stat fails with neither a missing target nor a loop.
    fs::symlink(&"x".repeat(300), &root.join("skills/unreachable")).await.unwrap();
    fs::mkdir(&root.join("skills/unreachable-file"), MkdirOptions::RECURSIVE).await.unwrap();
    fs::symlink(&"x".repeat(300), &root.join("skills/unreachable-file/SKILL.md")).await.unwrap();

    let found = scan_skills(&skills).await.unwrap();
    assert_eq!(
        found.iter().map(|s| (s.name.as_str(), s.is_symlink, s.description.as_deref(), s.error.is_some())).collect::<Vec<_>>(),
        [
            ("bad-yaml", false, None, true),
            ("brainstorming", true, Some("Shared"), false),
            ("dangling", true, None, true),
            ("dir-skill-file", false, None, true),
            ("review", false, Some("Review it"), false),
            ("unreachable", true, None, true),
            ("unreachable-file", false, None, true),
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
    fs::symlink(&"x".repeat(300), &root.join("commands/unreachable.md")).await.unwrap();

    let flat = scan_commands(&commands, ScanCommandsOptions { nested: false }).await.unwrap();
    assert_eq!(
        flat.iter().map(|c| (c.name.as_str(), c.description.as_deref(), c.is_symlink, c.error.is_some())).collect::<Vec<_>>(),
        [
            ("broken", None, false, true),
            ("dangling", None, true, true),
            ("linked", Some("Linked"), true, false),
            ("plain", None, false, false),
            ("review", Some("Review"), false, false),
            ("unreachable", None, true, true),
        ]
    );
    let nested = scan_commands(&commands, ScanCommandsOptions { nested: true }).await.unwrap();
    let names: Vec<_> = nested.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["broken", "dangling", "git/pr", "linked", "plain", "review", "unreachable"]);
    assert_eq!(nested[2].file, root.join("commands/git/pr.md"));
    assert_eq!(scan_commands(&root.join("missing"), ScanCommandsOptions { nested: true }).await.unwrap(), []);
}

/// scanCommands lists a folder it cannot read with an error, beside the other commands
#[rt::test]
async fn scan_commands_lists_a_folder_it_cannot_read_with_an_error_beside_the_other_commands() {
    if rt::process::getuid() == 0 {
        return; // root reads any folder
    }
    let root = temp_dir("orquester-profile-md-");
    let (commands, folder) = (root.join("commands"), root.join("commands/git"));
    root.write("commands/git.md", "body");
    root.write("commands/git/pr.md", "body");
    fs::chmod(&folder, 0o000).await.unwrap();
    let found = scan_commands(&commands, ScanCommandsOptions { nested: true }).await;
    fs::chmod(&folder, 0o700).await.unwrap();
    let found: Vec<_> = found.unwrap().into_iter().map(|c| (c.name, c.file, c.error.is_some())).collect();
    assert_eq!(found, [("git/".to_owned(), folder, true), ("git".to_owned(), root.join("commands/git.md"), false)]);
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

fn write_options(root: &TempDir) -> MarkdownWriteOptions {
    MarkdownWriteOptions::new(Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: root.join("backups"), now: None })), "claude")
}
fn draft(name: &str, frontmatter: &str, body: &str) -> MarkdownDocumentDraft {
    let frontmatter = rt::json::parse(frontmatter).unwrap().as_object().unwrap().clone();
    MarkdownDocumentDraft { name: name.to_owned(), frontmatter, body: body.to_owned() }
}

/// Not in the TS suite; the texts are what the TS `writeSkill` writes.
#[rt::test]
async fn write_skill_puts_the_name_first_in_a_new_file_and_merges_into_an_old_one() {
    let root = temp_dir("orquester-profile-md-");
    let (skills, options) = (root.join("skills"), write_options(&root));
    let new = draft("new-one", r#"{"description":"Review: it","2":"two","gone":null,"__proto__":{"x":1}}"#, "b\n");
    let written = write_skill(&skills, new, &options).await.unwrap();
    assert_eq!((written.path.as_str(), written.backup), (root.join("skills/new-one/SKILL.md").as_str(), None));
    assert_eq!(fs::read_file_to_string(&written.path).await.unwrap(), "---\n\"2\": two\nname: new-one\ndescription: \"Review: it\"\n---\nb\n");

    let on_disk = "\u{feff}---\r\ndescription: d\r\nname: other\r\nkeep: &a [1, 2]\r\nalso: *a\r\ndrop: 1\r\nday: 2024-01-01\r\n---\r\nold";
    let file = root.write("skills/old/SKILL.md", on_disk);
    let edit = draft("old", r#"{"drop":null,"description":"new","extra":{"a":1.5,"b":[true,"yes","1"]}}"#, "---\nx\n");
    let backup = write_skill(&skills, edit, &options).await.unwrap().backup.unwrap();
    assert_eq!(fs::read_file_to_string(&backup).await.unwrap(), on_disk);
    assert_eq!(
        fs::read_file_to_string(&file).await.unwrap(),
        "---\ndescription: new\nname: old\nkeep: &a1\n  - 1\n  - 2\nalso: *a1\nday: 2024-01-01\nextra:\n  a: 1.5\n  b:\n    - true\n    - yes\n    - \"1\"\n---\n---\nx\n"
    );
    write_skill(&skills, draft("old", "{}", "z"), &options.with_merge_existing(false)).await.unwrap();
    assert_eq!(fs::read_file_to_string(&file).await.unwrap(), "---\nname: old\n---\nz");
}

/// Not in the TS suite; the texts are what the TS `writeCommand` writes.
#[rt::test]
async fn write_command_writes_one_folder_deep_and_quotes_for_yaml_1_1() {
    let root = temp_dir("orquester-profile-md-");
    let (commands, options) = (root.join("c"), write_options(&root).with_yaml(FrontmatterYaml::V1_1));
    let created = write_command(&commands, draft("git/pr", r#"{"day":"2024-01-01","on":"yes","n":"1:30"}"#, "go"), &options).await.unwrap();
    assert_eq!(created.path, root.join("c/git/pr.md"));
    let text = fs::read_file_to_string(&created.path).await.unwrap();
    assert_eq!(text, "---\nday: \"2024-01-01\"\n\"on\": \"yes\"\n\"n\": \"1:30\"\n---\ngo");
    write_command(&commands, draft("git/pr", r#"{"n":null,"day":null,"on":null}"#, "---\nq"), &options).await.unwrap();
    assert_eq!(fs::read_file_to_string(&created.path).await.unwrap(), "---\n---\n---\nq");

    for name in ["Bad", "a/b/c", "..", "a b"] {
        let error = write_command(&commands, draft(name, "{}", ""), &options).await.unwrap_err();
        let expected = format!(
            "\"{name}\" is not a valid command name: use lowercase letters, digits and single hyphens, with at most one \"/\" folder level."
        );
        assert_eq!((error.code(), error.message()), (Some("INVALID_NAME"), expected.as_str()));
    }
}
