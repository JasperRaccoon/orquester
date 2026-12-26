//! Port of apps/daemon/src/agent-isolation/claude-plugin.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};
use serde_json::Value;

struct Dirs {
    root: TempDir,
    plugin_dir: String,
}

fn setup() -> Dirs {
    let root = temp_dir("claude-plugin-");
    root.write("src/pdf/SKILL.md", "---\nname: pdf\ndescription: PDFs\n---\nBody\n");
    root.write("src/pdf/scripts/run.sh", "#!/bin/sh\n");
    fs::sync::symlink("/etc/passwd", &root.join("src/pdf/leak")).unwrap();
    // A skill whose source is itself a symlink (the host links skill directories).
    root.write("real-review/SKILL.md", "---\nname: code-review\ndescription: r\n---\n");
    fs::sync::symlink(&root.join("real-review"), &root.join("src/code-review")).unwrap();
    Dirs { plugin_dir: root.join("prepared/claude/plugin"), root }
}

fn command(name: &str, markdown: &str) -> ClaudePluginCommand {
    ClaudePluginCommand { name: name.into(), markdown: markdown.into() }
}

impl Dirs {
    fn skill(&self, name: &str, source: &str) -> ClaudePluginSkill {
        ClaudePluginSkill { name: name.into(), source_dir: self.root.join(source) }
    }
    fn input(&self) -> ClaudeLocalPluginInput {
        ClaudeLocalPluginInput {
            dir: self.plugin_dir.clone(),
            name: "orquester-profile".into(),
            description: None,
            skills: vec![self.skill("pdf", "src/pdf"), self.skill("code-review", "src/code-review")],
            commands: vec![command("deploy", "---\ndescription: Deploy\n---\nDeploy $ARGUMENTS\n"), command("git/pr", "Open a PR\n")],
        }
    }
    async fn read(&self, relative: &str) -> String {
        fs::read_file_to_string(&join(&[&self.plugin_dir, relative])).await.unwrap()
    }
}

async fn sorted(dir: &str) -> Vec<String> {
    let mut names = fs::readdir(dir).await.unwrap();
    rt::sort::sort(&mut names);
    names
}

/// writes a valid plugin layout and returns Claude's ids
#[rt::test]
async fn writes_a_valid_plugin_layout_and_returns_claudes_ids() {
    let dirs = setup();
    let result = generate_claude_local_plugin(&dirs.input()).await.unwrap();
    let strings = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    assert_eq!(
        result,
        ClaudeLocalPlugin {
            path: dirs.plugin_dir.clone(),
            name: "orquester-profile".into(),
            skill_ids: strings(&["orquester-profile:pdf", "orquester-profile:code-review"]),
            command_ids: strings(&["orquester-profile:deploy", "orquester-profile:git:pr"]),
            allowlist: strings(&[
                "orquester-profile:pdf",
                "orquester-profile:code-review",
                "orquester-profile:deploy",
                "orquester-profile:git:pr"
            ]),
        }
    );
    let manifest: Value = rt::json::parse(&dirs.read(".claude-plugin/plugin.json").await).unwrap();
    assert_eq!(manifest["name"], "orquester-profile");
    assert!(manifest["description"].is_string());
    assert_eq!(sorted(&dirs.plugin_dir).await, [".claude-plugin", "commands", "skills"]);
    assert_eq!(dirs.read("skills/pdf/SKILL.md").await, "---\nname: pdf\ndescription: PDFs\n---\nBody\n");
    assert_eq!(dirs.read("skills/pdf/scripts/run.sh").await, "#!/bin/sh\n");
    // A symlink inside a skill is not carried into the plugin.
    assert!(fs::lstat(&join(&[&dirs.plugin_dir, "skills", "pdf", "leak"])).await.is_err());
    // A symlinked skill source is copied as a real directory.
    assert!(fs::lstat(&join(&[&dirs.plugin_dir, "skills", "code-review"])).await.unwrap().is_directory());
    assert_eq!(dirs.read("commands/deploy.md").await, "---\ndescription: Deploy\n---\nDeploy $ARGUMENTS\n");
    assert_eq!(dirs.read("commands/git/pr.md").await, "Open a PR\n");
}

/// replaces a previous generation as a whole and leaves no staging behind
#[rt::test]
async fn replaces_a_previous_generation_as_a_whole() {
    let dirs = setup();
    generate_claude_local_plugin(&dirs.input()).await.unwrap();
    let next = ClaudeLocalPluginInput { skills: vec![], commands: vec![command("only", "x")], ..dirs.input() };
    let result = generate_claude_local_plugin(&next).await.unwrap();
    assert_eq!(result.allowlist, ["orquester-profile:only"]);
    assert_eq!(sorted(&dirs.plugin_dir).await, [".claude-plugin", "commands"]);
    assert_eq!(sorted(&join(&[&dirs.plugin_dir, "commands"])).await, ["only.md"]);
    assert_eq!(sorted(&dirs.root.join("prepared/claude")).await, ["plugin"]);
}

/// writes an empty plugin (manifest only) for an empty kit
#[rt::test]
async fn writes_an_empty_plugin_for_an_empty_kit() {
    let dirs = setup();
    let input = ClaudeLocalPluginInput { dir: dirs.plugin_dir.clone(), name: "p".into(), ..Default::default() };
    let result = generate_claude_local_plugin(&input).await.unwrap();
    assert_eq!(result.allowlist, Vec::<String>::new());
    assert_eq!(sorted(&dirs.plugin_dir).await, [".claude-plugin"]);
}

/// refuses bad names, clashing ids and a skill without SKILL.md, keeping the previous plugin
#[rt::test]
async fn refuses_bad_names_clashing_ids_and_a_skill_without_skill_md() {
    let dirs = setup();
    generate_claude_local_plugin(&dirs.input()).await.unwrap();
    for (input, message) in [
        (ClaudeLocalPluginInput { name: "bad:name".into(), ..dirs.input() }, "plugin name"),
        (ClaudeLocalPluginInput { name: "a b".into(), ..dirs.input() }, "plugin name"),
        (ClaudeLocalPluginInput { skills: vec![dirs.skill("Bad_Name", "src/pdf")], ..dirs.input() }, "skill name"),
        (ClaudeLocalPluginInput { commands: vec![command("../x", "")], ..dirs.input() }, "command name"),
        (ClaudeLocalPluginInput { commands: vec![command("pdf", "")], ..dirs.input() }, "both be named \"orquester-profile:pdf\""),
        (ClaudeLocalPluginInput { skills: vec![dirs.skill("empty", "nowhere")], ..dirs.input() }, "no SKILL.md"),
    ] {
        let error = generate_claude_local_plugin(&input).await.unwrap_err();
        assert!(error.message().contains(message), "{} should name: {message}", error.message());
    }
    assert_eq!(sorted(&dirs.plugin_dir).await, [".claude-plugin", "commands", "skills"]);
    assert_eq!(sorted(&dirs.root.join("prepared/claude")).await, ["plugin"]);
}
