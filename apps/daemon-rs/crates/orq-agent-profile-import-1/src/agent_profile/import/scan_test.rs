//! TS covers this module from `import.test.ts` (its store's crate); the outcomes here are what the TS module answers.
use super::*;
use rt::testing::{TempDir, temp_dir};

fn link(dir: &TempDir, target: &str, path: &str) {
    rt::fs::sync::mkdir(&rt::path::dirname(&dir.join(path)), rt::fs::MkdirOptions::RECURSIVE).unwrap();
    rt::fs::sync::symlink(target, &dir.join(path)).unwrap();
}

fn skill(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\nUse it.\n")
}

#[rt::test]
async fn lists_skills_and_commands_and_notes_what_it_skips() {
    let dir = temp_dir("orquester-import-scan-");
    dir.write("README.md", "# Skills\n");
    dir.write(".git/SKILL.md", skill("git", "Git"));
    dir.write("node_modules/dep/SKILL.md", skill("dep", "Dep"));
    dir.write("skills/alpha/SKILL.md", skill("alpha", "Alpha"));
    dir.write("skills/alpha/nested/SKILL.md", skill("nested", "Inside a skill"));
    dir.write("skills/Beta Skill/SKILL.md", skill("Not Valid", "'  Beta '"));
    dir.write("skills/linked/SKILL.md", skill("linked", "Linked"));
    link(&dir, "/etc/passwd", "skills/linked/sub/passwd");
    link(&dir, "/etc/hostname", "skills/link-skill/SKILL.md");
    dir.write("skills/dir-skill/SKILL.md/x", "");
    link(&dir, "../skills/alpha", "skills/alias");
    dir.write("skills/broken/SKILL.md", "---\n- a\n---\n");
    dir.write("skills/huge/SKILL.md", "x".repeat(1024 * 1024 + 1));
    dir.write("skills/!!!/SKILL.md", "x");
    dir.write("a/b/c/d/e/six/SKILL.md", skill("six", "Deep"));
    dir.write("a/b/c/d/e/f/seven/SKILL.md", skill("seven", "Too deep"));
    dir.write("commands/review.md", "---\ndescription: Review\n---\nReview\n");
    dir.write("commands/git/pr.MD", "---\ndescription: 5\n---\nx\n");
    dir.write("commands/git/deep/no.md", "too deep\n");
    dir.write("commands/notes.txt", "x");
    dir.write("commands/---.md", "x");
    dir.write("commands/***/a.md", "x");
    dir.write("commands/.git/a.md", "x");
    dir.write("commands/bad.md", "---\n- a\n---\n");
    link(&dir, "/etc/passwd", "commands/evil.md");
    link(&dir, "/etc/passwd", "commands/folder");
    dir.write(".claude/commands/Hello World.md", "Say hello\n");
    for i in 0..12 {
        link(&dir, "x", &format!("links/l{i:02}"));
    }

    let scan = scan_import_tree(dir.path(), "repo").await.unwrap();
    let found: Vec<_> = scan.candidates.iter().map(|c| (c.r#ref.as_str(), c.kind.as_str(), c.name.as_str(), c.description.as_deref())).collect();
    assert_eq!(
        found,
        [
            (".claude/commands/Hello World.md", "command", "hello-world", None),
            ("a/b/c/d/e/six", "skill", "six", Some("Deep")),
            ("commands/git/pr.MD", "command", "git/pr", None),
            ("commands/review.md", "command", "review", Some("Review")),
            ("skills/Beta Skill", "skill", "beta-skill", Some("Beta")),
            ("skills/alpha", "skill", "alpha", Some("Alpha")),
        ]
    );
    assert!(scan.candidates.iter().all(|c| c.path == dir.join(&c.r#ref)));
    let mut notes: Vec<String> = [
        "Skipped commands/***/a.md: no valid command name could be made from it.",
        "Skipped commands/---.md: no valid command name could be made from it.",
        "Skipped commands/bad.md: it could not be read (Invalid YAML frontmatter: it must be a mapping of keys to values.).",
        "Skipped commands/evil.md: it is a symlink.",
        "Skipped skills/!!!: no valid skill name could be made from it.",
        "Skipped skills/broken: SKILL.md could not be read (Invalid YAML frontmatter: it must be a mapping of keys to values.).",
        "Skipped skills/dir-skill: its SKILL.md is not a file.",
        "Skipped skills/huge: SKILL.md could not be read (it is larger than 1048576 bytes).",
        "Skipped skills/link-skill: its SKILL.md is a symlink.",
        "Skipped skills/linked: it contains a symlink (sub/passwd).",
        "Skipped symlink commands/folder.",
    ]
    .map(str::to_owned)
    .to_vec();
    notes.extend((0..9).map(|i| format!("Skipped symlink links/l{i:02}.")));
    notes.push("Skipped 4 more symlinks.".into());
    assert_eq!(scan.notes, notes);
}

#[rt::test]
async fn a_skill_at_the_root_is_named_after_the_repository_and_only_500_items_are_offered() {
    let dir = temp_dir("orquester-import-scan-");
    dir.write("root/SKILL.md", "Use it.\n");
    let scan = scan_import_tree(&dir.join("root"), "My_Skill").await.unwrap();
    assert_eq!((scan.candidates[0].r#ref.as_str(), scan.candidates[0].name.as_str()), (".", "my-skill"));

    for i in 0..501 {
        dir.write(&format!("many/commands/c{i}.md"), "x");
    }
    let scan = scan_import_tree(&dir.join("many"), "many").await.unwrap();
    assert_eq!((scan.candidates.len(), scan.notes), (500, vec!["Only the first 500 items are offered.".to_owned()]));
}

/// A hostile tree as deep as a path can be must not exhaust the stack.
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "a path is at most 1024 bytes there")]
async fn a_skill_nested_as_deep_as_paths_go_is_searched_for_symlinks() {
    let dir = temp_dir("orquester-import-scan-");
    dir.write("deep/SKILL.md", skill("deep", "Deep"));
    let inside = format!("deep{}", "/a".repeat((4000 - dir.path().len()) / 2));
    link(&dir, "x", &format!("{inside}/link"));
    let scan = scan_import_tree(dir.path(), "repo").await.unwrap();
    assert!(scan.candidates.is_empty());
    assert!(scan.notes[0].ends_with("/a/link)."));
}

#[test]
fn skill_names() {
    let cut = "a".repeat(63);
    let cases = [
        ("Beta Skill", Some("beta-skill")),
        ("Crème Brûlée", Some("creme-brulee")),
        ("--a__b--", Some("a-b")),
        ("ﬁle", Some("file")),
        ("İx", Some("ix")),
        ("日本", None),
        ("½ cup", Some("1-2-cup")),
        ("Ⅷ", Some("viii")),
        ("", None),
        (&format!("{cut}-b"), Some(cut.as_str())),
    ];
    for (raw, name) in cases {
        assert_eq!(to_skill_name(raw).as_deref(), name, "{raw}");
    }
}
