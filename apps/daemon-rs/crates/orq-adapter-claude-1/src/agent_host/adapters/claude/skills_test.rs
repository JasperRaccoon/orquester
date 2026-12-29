//! Port of the discovery, plugin, parser and dispatch suites of apps/daemon/src/agent-host/adapters/claude/skills.test.ts. Its
//! AskUserQuestion suites test `questions.ts`, which is `orq-adapter-claude-2`'s.
use super::super::skill_dispatch::plan_claude_skill_dispatch;
use super::*;
use orq_agent_isolation_1::agent_isolation::claude_names::claude_plugin_entry_ids;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn write_skill(root: &TempDir, dir: &str, name: &str, frontmatter: &str) {
    root.write(&format!("{dir}/{name}/SKILL.md"), format!("{frontmatter}\nDo the thing.\n"));
}

/// A temp dir that is the user's home: the walk for project skills stops below it, so what lies above the fixtures is never read.
fn home_dir() -> TempDir {
    let root = temp_dir("orq-claude-skills-");
    rt::env::set("HOME", root.join(""));
    root
}

/// Makes `worktree` a linked worktree of the repository at `repo`, as git records one, and answers both paths.
fn link_worktree(root: &TempDir) -> (String, String) {
    let (repo, worktree) = (root.join("repo"), root.join("worktree"));
    root.write("worktree/.git", format!("gitdir: {repo}/.git/worktrees/wt\n"));
    root.write("repo/.git/worktrees/wt/commondir", "../..\n");
    root.write("repo/.git/worktrees/wt/gitdir", format!("{worktree}/.git\n"));
    (repo, worktree)
}

/// TS `before`: a config dir (`config`) and a project (`project`).
fn fixture() -> TempDir {
    let root = home_dir();
    let user = |name: &str, frontmatter: &str| write_skill(&root, "config/skills", name, frontmatter);
    user("deploy", "---\ndescription: Ship the app\n---");
    user("shared", "---\ndescription: The user copy wins\n---");
    user("agent-only", "---\ndescription: Reserved\nuser-invocable: no\n---");
    user("user-only", "---\ndescription: The user must start it\ndisable-model-invocation: yes\n---");
    user("probe-alias", "---\nname: probe-alias-frontmatter\ndescription: Named by its directory\n---");
    // A frontmatter block that is a sequence, not a mapping: the CLI would not load it either.
    user("broken", "---\n  - a\n  - b\n---");
    // No frontmatter at all is not malformed; the skill still exists.
    user("bare", "# Just a body");
    write_skill(&root, "project/.claude/skills", "shared", "---\ndescription: The project copy loses\n---");
    write_skill(&root, "project/.claude/skills", "project-thing", "---\ndescription: Project scoped\n---");
    let settings = "{\n  // a comment the CLI tolerates\n  \"skillOverrides\": { \"deploy\": \"off\" },\n}\n";
    root.write("project/.claude/settings.json", settings);
    root
}

async fn discover(config_dir: &str, cwd: Option<&str>) -> Vec<Skill> {
    let input = DiscoverClaudeSkillsInput { config_dir: config_dir.to_owned(), cwd: cwd.map(str::to_owned), ..Default::default() };
    discover_claude_skills(input).await
}
async fn discover_fixture(root: &TempDir) -> Vec<Skill> {
    discover(&root.join("config"), Some(&root.join("project"))).await
}
fn find<'s>(skills: &'s [Skill], name: &str) -> Option<&'s Skill> {
    skills.iter().find(|skill| skill.name == name)
}
fn names(skills: &[Skill]) -> Vec<&str> {
    skills.iter().map(|skill| skill.name.as_str()).collect()
}
fn plugin_names(skills: &[Skill]) -> Vec<&str> {
    skills.iter().filter(|skill| skill.scope == Some(SkillScope::Plugin)).map(|skill| skill.name.as_str()).collect()
}

/// "scans both roots, user first, and names a skill by its directory"
#[rt::test]
async fn scans_both_roots_user_first_and_names_a_skill_by_its_directory() {
    let root = fixture();
    let skills = discover_fixture(&root).await;

    assert_eq!(find(&skills, "project-thing").unwrap().scope, Some(SkillScope::Project));
    assert_eq!(find(&skills, "deploy").unwrap().scope, Some(SkillScope::User));

    // The user root wins on a name collision, matching the CLI.
    let shared = find(&skills, "shared").unwrap();
    assert_eq!(shared.scope, Some(SkillScope::User));
    assert_eq!(shared.description.as_deref(), Some("The user copy wins"));

    // Identity is the DIRECTORY name, not the frontmatter `name`.
    assert!(find(&skills, "probe-alias").is_some());
    assert!(find(&skills, "probe-alias-frontmatter").is_none());

    // Malformed frontmatter means the CLI would not load it either.
    assert!(find(&skills, "broken").is_none());
    // Absent frontmatter is not malformed.
    assert_eq!(find(&skills, "bare").unwrap().description, None);
}

/// "reads the two inverse invocability flags, YAML-1.1 spellings included"
#[rt::test]
async fn reads_the_two_inverse_invocability_flags() {
    let root = fixture();
    let skills = discover_fixture(&root).await;
    assert_eq!(find(&skills, "agent-only").unwrap().user_invocable, Some(false));
    assert_eq!(find(&skills, "user-only").unwrap().user_invocation_only, Some(true));
    assert_eq!(find(&skills, "deploy").unwrap().user_invocable, None);
}

/// "honours skillOverrides from a lenient settings file"
#[rt::test]
async fn honours_skill_overrides_from_a_lenient_settings_file() {
    let root = fixture();
    // A disabled skill is reported disabled rather than dropped, so the picker can grey it out instead of silently losing it.
    assert!(!find(&discover_fixture(&root).await, "deploy").unwrap().enabled);
}

/// "only offers enabled, user-invocable skills to the dispatcher"
#[rt::test]
async fn only_offers_enabled_user_invocable_skills_to_the_dispatcher() {
    let root = fixture();
    let names = dispatchable_skill_names(&discover_fixture(&root).await);
    assert!(names.contains("user-only"));
    assert!(names.contains("shared"));
    assert!(!names.contains("agent-only"), "user-invocable: false is reserved for the agent");
    assert!(!names.contains("deploy"), "a disabled skill is never dispatchable");
}

/// "reads frontmatter whose lists are not indented and whose description spans lines"
#[rt::test]
async fn reads_flat_lists_and_descriptions_that_span_lines() {
    let root = home_dir();
    let skill = |name: &str, frontmatter: &str| write_skill(&root, "config/skills", name, &format!("---\n{frontmatter}\n---"));
    skill("flat-list", "description: Listed\nallowed-tools:\n- Bash\n- Read\nuser-invocable: no");
    skill("folded", "description: >-\n  Ship the\n  app.\n\n  # Steps\n    - one\n    - two\nname: x");
    skill("literal", "description: |\n  Ship\n  it\nname: x");
    skill("plain", "description: Ship the\n  app\nname: x");
    skill("sequence", "- description: a\n- b: c");

    let skills = discover(&root.join("config"), None).await;
    let listed: Vec<_> = skills.iter().map(|skill| (skill.name.as_str(), skill.description.as_deref().unwrap())).collect();
    let folded = "Ship the app.\n# Steps\n  - one\n  - two";
    assert_eq!(listed, [("flat-list", "Listed"), ("folded", folded), ("literal", "Ship\nit"), ("plain", "Ship the app")]);
    assert_eq!(skills[0].user_invocable, Some(false), "the keys after the list are read");
}

/// "reads a frontmatter value without its comment, and a '#' inside quotes as text"
#[rt::test]
async fn reads_a_frontmatter_value_without_its_comment() {
    let root = home_dir();
    let skill = |name: &str, frontmatter: &str| write_skill(&root, "config/skills", name, &format!("---\n{frontmatter}\n---"));
    skill("double", "description: \"Fix\n  #12 # now\" # why\n  # more");
    skill("flag", "description: Ship C# # soon\ndisable-model-invocation: true # the user starts it");
    skill("plain", "description: Ship # one\n  # two\n  it # three");
    skill("single", "description: 'It''s #1' # why");

    let skills = discover(&root.join("config"), None).await;
    let listed: Vec<_> = skills.iter().map(|skill| (skill.name.as_str(), skill.description.as_deref().unwrap())).collect();
    assert_eq!(listed, [("double", "Fix #12 # now"), ("flag", "Ship C#"), ("plain", "Ship it"), ("single", "It''s #1")]);
    assert_eq!(skills[1].user_invocation_only, Some(true));
}

/// "lists the project skills of the cwd's ancestors below the home, the nearest copy winning"
#[rt::test]
async fn lists_the_project_skills_of_the_cwds_ancestors_below_the_home() {
    let root = home_dir();
    write_skill(&root, "workspace/project/.claude/skills", "both", "---\ndescription: Near\n---");
    write_skill(&root, "workspace/.claude/skills", "both", "---\ndescription: Far\n---");
    write_skill(&root, "workspace/.claude/skills", "release", "---\n---");
    write_skill(&root, ".claude/skills", "home-skill", "---\n---");

    let skills = discover(&root.join("nope"), Some(&root.join("workspace/project"))).await;
    assert_eq!(names(&skills), ["both", "release"]);
    assert_eq!(skills[0].description.as_deref(), Some("Near"));
    assert!(skills.iter().all(|skill| skill.scope == Some(SkillScope::Project)));
}

/// "lists the main checkout's project skills in a linked worktree whose root has no `.claude/skills`"
#[rt::test]
async fn lists_the_main_checkouts_project_skills_in_a_linked_worktree() {
    let root = home_dir();
    link_worktree(&root);
    write_skill(&root, "repo/.claude/skills", "main-skill", "---\n---");
    write_skill(&root, "worktree/sub/.claude/skills", "sub-skill", "---\n---");
    let (config, cwd) = (root.join("nope"), root.join("worktree/sub"));
    assert_eq!(names(&discover(&config, Some(&cwd)).await), ["main-skill", "sub-skill"]);
    write_skill(&root, "worktree/.claude/skills", "own-skill", "---\n---");
    assert_eq!(names(&discover(&config, Some(&cwd)).await), ["own-skill", "sub-skill"]);
}

/// "an Agent Profile chat lists the project's skill, whatever the user's skills and settings say of that name"
#[rt::test]
async fn an_agent_profile_chat_lists_the_projects_skill() {
    let root = home_dir();
    write_skill(&root, "config/skills", "deploy", "---\ndescription: User\n---");
    write_skill(&root, "config/skills", "mine", "---\n---");
    root.write("config/settings.json", r#"{"skillOverrides":{"deploy":"off"}}"#);
    write_skill(&root, "project/.claude/skills", "deploy", "---\ndescription: Project\n---");

    let skills = discover_claude_skills(DiscoverClaudeSkillsInput {
        config_dir: root.join("config"),
        cwd: Some(root.join("project")),
        plugin_cache_dir: None,
        plugin_dirs: Some(Vec::new()),
    })
    .await;
    assert_eq!(names(&skills), ["deploy"]);
    assert_eq!(skills[0].description.as_deref(), Some("Project"));
    assert!(skills[0].enabled);
}

/// "returns nothing rather than throwing for a missing config dir"
#[rt::test]
async fn returns_nothing_for_a_missing_config_dir() {
    let root = home_dir();
    assert_eq!(discover(&root.join("nope"), None).await, []);
}

/// "lists the settings files in the CLI's precedence order"
#[rt::test]
async fn lists_the_settings_files_in_the_clis_precedence_order() {
    let root = home_dir();
    let names = ["project-over-user", "local-over-project", "root-over-local"];
    root.write("repo/.git/HEAD", "");
    for name in names {
        write_skill(&root, "user/skills", name, "---\ndescription: Precedence\n---");
    }
    let settings = |file: &str, overrides: Value| root.write(file, json::stringify(&json!({ "skillOverrides": overrides })));
    settings("user/settings.json", json!({ "project-over-user": "off", "local-over-project": "off", "root-over-local": "off" }));
    settings("repo/app/.claude/settings.json", json!({ "project-over-user": "on", "local-over-project": "off" }));
    settings("repo/app/.claude/settings.local.json", json!({ "local-over-project": "on", "root-over-local": "off" }));
    settings("repo/.claude/settings.local.json", json!({ "root-over-local": "on" }));

    let skills = discover(&root.join("user"), Some(&root.join("repo/app"))).await;
    for name in names {
        assert!(find(&skills, name).unwrap().enabled, "{name}");
    }
}

// Adapted from T3 Code (MIT): apps/server/src/provider/Drivers/ClaudeSkills.test.ts

/// A plugin install dir with an optional manifest and `skills/<name>/SKILL.md` entries.
fn write_plugin(root: &TempDir, dir: &str, manifest: Option<&str>, skills: &[(&str, &str)]) -> String {
    if let Some(manifest) = manifest {
        root.write(&format!("{dir}/.claude-plugin/plugin.json"), manifest);
    }
    for (name, frontmatter) in skills {
        write_skill(root, &format!("{dir}/skills"), name, frontmatter);
    }
    root.join(dir)
}
/// An account config dir whose registry and user settings are these.
fn account(root: &TempDir, name: &str, plugins: Value, enabled_plugins: Value) -> String {
    let registry = json!({ "version": 2, "plugins": plugins });
    root.write(&format!("{name}/plugins/installed_plugins.json"), json::stringify(&registry));
    root.write(&format!("{name}/settings.json"), json::stringify(&json!({ "enabledPlugins": enabled_plugins })));
    root.join(name)
}
fn user(install_path: &str) -> Value {
    json!({ "scope": "user", "installPath": install_path, "version": "1.0.0" })
}

/// "lists an enabled plugin's skills as plugin:skill, and none of a disabled or uninstalled one"
#[rt::test]
async fn lists_an_enabled_plugins_skills_as_plugin_colon_skill() {
    let root = fixture();
    let skills = [
        ("review", "---\ndescription: Review the diff\n---"),
        ("agent-side", "---\nuser-invocable: false\n---"),
        ("with space", "---\ndescription: Sanitised\n---"),
        ("broken", "---\n  - a\n---"),
    ];
    let alpha = write_plugin(&root, "cache/alpha", Some(r#"{"name":"alpha"}"#), &skills);
    let beta = write_plugin(&root, "cache/beta", Some(r#"{"name":"beta"}"#), &[("lint", "---\n---")]);
    let config = account(
        &root,
        "plugins",
        json!({ "alpha@market": [user(&alpha)], "beta@market": [user(&beta)] }),
        json!({ "alpha@market": true, "beta@market": false, "ghost@market": true }),
    );

    let skills = discover(&config, Some(&root.join("project"))).await;
    assert_eq!(plugin_names(&skills), ["alpha:agent-side", "alpha:review", "alpha:with-space"]);
    let review = find(&skills, "alpha:review").unwrap();
    assert_eq!(review.description.as_deref(), Some("Review the diff"));
    assert_eq!(review.path, join(&[&alpha, "skills", "review", "SKILL.md"]));
    assert!(review.enabled);
    assert_eq!(find(&skills, "alpha:agent-side").unwrap().user_invocable, Some(false));
    assert!(dispatchable_skill_names(&skills).contains("alpha:review"), "a plugin skill dispatches as /plugin:skill");
    // The project's own skills are still there beside them.
    assert!(find(&skills, "project-thing").is_some());
}

/// "follows the settings precedence for enabledPlugins, an extended value replacing without enabling"
#[rt::test]
async fn follows_the_settings_precedence_for_enabled_plugins() {
    let root = home_dir();
    let alpha = write_plugin(&root, "cache/alpha", Some(r#"{"name":"alpha"}"#), &[("one", "---\n---")]);
    let beta = write_plugin(&root, "cache/beta", Some(r#"{"name":"beta"}"#), &[("two", "---\n---")]);
    let gamma = write_plugin(&root, "cache/gamma", Some(r#"{"name":"gamma"}"#), &[("three", "---\n---")]);
    let config = account(
        &root,
        "plugins",
        json!({ "alpha@m": [user(&alpha)], "beta@m": [user(&beta)], "gamma@m": [user(&gamma)] }),
        json!({ "alpha@m": true, "beta@m": true, "gamma@m": false }),
    );
    let settings = r#"{ "enabledPlugins": { "alpha@m": false, "beta@m": { "source": "x" }, "gamma@m": true, }, }"#;
    root.write("project/.claude/settings.json", settings);
    assert_eq!(plugin_names(&discover(&config, Some(&root.join("project"))).await), ["gamma:three"]);
}

/// "tolerates a malformed manifest or registry, and keeps a plugin's skills inside the plugin"
#[rt::test]
async fn tolerates_malformed_plugins_and_keeps_their_skills_inside() {
    let root = home_dir();
    write_skill(&root, "cache/outside", "escaped", "---\n---");
    let nameless = write_plugin(&root, "cache/nameless", Some("{ not json"), &[("tidy", "---\n---")]);
    let manifest = json::stringify(&json!({ "name": "declared", "skills": ["./extra", "../outside", "./linked"] }));
    let declared = write_plugin(&root, "cache/declared", Some(&manifest), &[("base", "---\n---")]);
    write_skill(&root, "cache/declared/extra", "added", "---\n---");
    sync::symlink(&root.join("cache/outside"), &root.join("cache/declared/linked")).unwrap();
    root.write("cache/single/SKILL.md", "---\nname: single:solo\ndescription: One\n---\nBody\n");
    let dotted = write_plugin(&root, "cache/dotted", Some(r#"{"name":"my.plugin"}"#), &[("x", "---\n---")]);
    let config = account(
        &root,
        "plugins",
        json!({
            "nameless@m": [user(&nameless)],
            "declared@m": [user(&declared)],
            "single@m": [user(&root.join("cache/single"))],
            "dotted@m": [user(&dotted)],
            "junk@m": [{ "scope": "galaxy", "installPath": nameless }, "nope"],
            "notalist@m": { "scope": "user" }
        }),
        json!({ "nameless@m": true, "declared@m": true, "single@m": true, "dotted@m": true, "junk@m": true, "notalist@m": true }),
    );
    // A manifest that does not read names the plugin after its id; `../outside` and a symlink out of the plugin are refused; a
    // single-skill plugin keeps its declared name; a dotted plugin name loads as written, as Claude Code loads it (`my.plugin:x`).
    let expected = ["declared:added", "declared:base", "my.plugin:x", "nameless:tidy", "single:solo"];
    assert_eq!(plugin_names(&discover(&config, None).await), expected);

    root.write("broken/plugins/installed_plugins.json", "{ truncated");
    root.write("broken/settings.json", r#"{"enabledPlugins":{"x@m":true}}"#);
    write_skill(&root, "broken/skills", "still-here", "---\n---");
    assert_eq!(names(&discover(&root.join("broken"), None).await), ["still-here"]);
}

/// "lists a plugin once, from its first install that exists, and a project install only in its project"
#[rt::test]
async fn lists_a_plugin_once_and_a_project_install_only_in_its_project() {
    let root = fixture();
    let cwd = root.join("project");
    let installed = write_plugin(&root, "cache/dup", Some(r#"{"name":"dup"}"#), &[("only", "---\n---")]);
    let scoped = write_plugin(&root, "cache/scoped", Some(r#"{"name":"scoped"}"#), &[("here", "---\n---")]);
    let config = account(
        &root,
        "plugins",
        json!({
            "dup@m": [user(&root.join("cache/gone")), user(&installed), user(&installed)],
            "scoped@m": [{ "scope": "project", "installPath": scoped, "projectPath": cwd }]
        }),
        json!({ "dup@m": true, "scoped@m": true }),
    );
    let in_project = discover(&config, Some(&cwd)).await;
    assert_eq!(plugin_names(&in_project), ["dup:only", "scoped:here"]);
    assert_eq!(find(&in_project, "dup:only").unwrap().path, join(&[&installed, "skills", "only", "SKILL.md"]));
    assert_eq!(find(&in_project, "scoped:here").unwrap().path, join(&[&scoped, "skills", "here", "SKILL.md"]));

    root.write("elsewhere/file", "");
    assert_eq!(plugin_names(&discover(&config, Some(&root.join("elsewhere"))).await), ["dup:only"]);
}

/// "applies a project install to a linked worktree of the same repository"
#[rt::test]
async fn applies_a_project_install_to_a_linked_worktree() {
    let root = home_dir();
    let (repo, worktree) = link_worktree(&root);
    let plugin = write_plugin(&root, "cache/wt", Some(r#"{"name":"wt"}"#), &[("s", "---\n---")]);
    let install = json!({ "scope": "local", "installPath": plugin, "projectPath": repo });
    let config = account(&root, "plugins", json!({ "wt@m": [install] }), json!({ "wt@m": true }));
    assert_eq!(plugin_names(&discover(&config, Some(&worktree)).await), ["wt:s"]);
}

/// "reads each account's own config dir, and CLAUDE_CODE_PLUGIN_CACHE_DIR when the CLI is given one"
#[rt::test]
async fn reads_each_accounts_own_config_dir_and_the_plugin_cache_dir() {
    let root = home_dir();
    let plugin = write_plugin(&root, "cache/acct", Some(r#"{"name":"acct"}"#), &[("s", "---\n---")]);
    let first = account(&root, "first", json!({ "acct@m": [user(&plugin)] }), json!({ "acct@m": true }));
    let second = account(&root, "second", json!({}), json!({ "acct@m": true }));
    assert_eq!(plugin_names(&discover(&first, None).await), ["acct:s"]);
    assert!(plugin_names(&discover(&second, None).await).is_empty(), "another account installed nothing");
    let plugin_cache_dir = Some(join(&[&first, "plugins"]));
    let input = DiscoverClaudeSkillsInput { config_dir: second, plugin_cache_dir, ..Default::default() };
    assert_eq!(plugin_names(&discover_claude_skills(input).await), ["acct:s"]);
}

/// "an Agent Profile's plugins replace the installed ones, named by manifest, else their directory"
#[rt::test]
async fn an_agent_profiles_plugins_replace_the_installed_ones() {
    let root = fixture();
    let plugin = write_plugin(&root, "cache/installed", Some(r#"{"name":"installed"}"#), &[("s", "---\n---")]);
    let config_dir = account(&root, "plugins", json!({ "installed@m": [user(&plugin)] }), json!({ "installed@m": true }));
    let review = [("review", "---\ndescription: Profile review\n---")];
    let generated = write_plugin(&root, "prepared/plugin", Some(r#"{"name":"developer"}"#), &review);
    let copied = write_plugin(&root, "prepared/plugins/item-1", None, &[("fmt", "---\n---")]);

    let skills = discover_claude_skills(DiscoverClaudeSkillsInput {
        config_dir,
        cwd: Some(root.join("project")),
        plugin_cache_dir: None,
        plugin_dirs: Some(vec![generated, copied.clone()]),
    })
    .await;
    assert_eq!(plugin_names(&skills), ["developer:review", "item-1:fmt"]);
    assert_eq!(names(&discover_claude_plugin_skills(&[copied]).await), ["item-1:fmt"]);
}

/// "a plugin whose manifest names it invalidly loads nothing, as the CLI refuses it"
#[rt::test]
async fn a_plugin_whose_manifest_names_it_invalidly_loads_nothing() {
    let root = home_dir();
    let bad = write_plugin(&root, "cache/bad", Some(r#"{"name":"bad name"}"#), &[("s", "---\n---")]);
    assert_eq!(discover_claude_plugin_skills(&[bad]).await, []);
}

/// "lists a profile plugin's skills under exactly the ids its skills allow-list carries"
///
/// The live session filters its list by the prepared allow-list (`claude_plugin_entry_ids`): any naming drift between the two hides a
/// skill the composer offers.
#[rt::test]
async fn lists_a_profile_plugins_skills_under_its_allow_list_ids() {
    let root = home_dir();
    let skills = [("my.folder", "---\nname: front-name\n---"), ("with space", "---\n---"), ("plain", "---\ndescription: d\n---")];
    let dir = write_plugin(&root, "plugins/item-9", Some(r#"{"name":"dot.plug","skills":["./one"]}"#), &skills);
    root.write("plugins/item-9/one/SKILL.md", "---\nname: dot.plug:So Lo\n---\nx\n");
    let nameless = write_plugin(&root, "plugins/item-10", None, &[("fmt", "---\n---")]);

    for (path, plugin_name) in [(&dir, "dot.plug"), (&nameless, "item-10")] {
        let skills = discover_claude_plugin_skills(std::slice::from_ref(path)).await;
        let mut listed = names(&skills);
        sort::sort(&mut listed);
        let mut allowed = claude_plugin_entry_ids(path, plugin_name, None).await;
        sort::sort(&mut allowed);
        assert_eq!(listed, allowed, "{plugin_name}");
    }
    let skills = discover_claude_plugin_skills(&[dir]).await;
    assert_eq!(names(&skills), ["dot.plug:my-folder", "dot.plug:plain", "dot.plug:So-Lo", "dot.plug:with-space"]);
    // ...and each dispatches as `/name`.
    let known = dispatchable_skill_names(&skills);
    let plan = plan_claude_skill_dispatch("$dot.plug:my-folder now", &known).unwrap();
    assert_eq!(plan.command_text, "/dot.plug:my-folder now");
    assert_eq!(plan_claude_skill_dispatch("costs $1.50.", &known), None);
}

/// "accepts the YAML 1.1 booleans the CLI accepts"
#[test]
fn accepts_the_yaml_1_1_booleans_the_cli_accepts() {
    for truthy in ["true", "yes", "on", "1", " Y "] {
        assert_eq!(parse_frontmatter_boolean(truthy), Some(true), "{truthy}");
    }
    for falsy in ["false", "no", "off", "0", "N"] {
        assert_eq!(parse_frontmatter_boolean(falsy), Some(false), "{falsy}");
    }
    assert_eq!(parse_frontmatter_boolean("maybe"), None);
}

/// "reads enabledPlugins leniently, an extended value as a replacement that enables nothing"
#[test]
fn reads_enabled_plugins_leniently() {
    let settings = "{ \"enabledPlugins\": { \"a@m\": true, \"b@m\": false, \"c@m\": {}, }, // x\n }";
    let map: Vec<(String, Option<bool>)> = read_enabled_plugins_from_settings(settings).unwrap().into_iter().collect();
    assert_eq!(map, [("a@m".to_owned(), Some(true)), ("b@m".to_owned(), Some(false)), ("c@m".to_owned(), None)]);
    assert_eq!(read_enabled_plugins_from_settings(r#"{ "enabledPlugins": [] }"#), None);
    assert_eq!(read_enabled_plugins_from_settings("not json"), None);
}

/// "reads a settings file leniently in two ways only: comments and trailing commas"
#[test]
fn a_settings_file_is_read_leniently_in_two_ways_only() {
    let names = |contents: &str| {
        read_skill_overrides_from_settings(contents).map(|overrides| overrides.into_keys().collect::<Vec<_>>())
    };
    let commented = r#"/* a // */{"skillOverrides":{"x//y":"on","a\"/*":"off","b,}":"name-only",/* z */},}//e"#;
    assert_eq!(names(commented).unwrap(), ["x//y", "a\"/*", "b,}"]);
    assert_eq!(names(r#"{"skillOverrides":{"b":"on"}} /* open"#), None);
    assert_eq!(names(r#"{"skillOverrides":{"b":"on"}} x"#), None);
    assert_eq!(names("\u{feff}{\"skillOverrides\":{\"b\":\"on\"}}"), None);
}

/// "drops every override in a file when one entry is invalid, as the CLI does"
#[test]
fn drops_every_override_in_a_file_when_one_entry_is_invalid() {
    assert_eq!(read_skill_overrides_from_settings("{ not json"), None);
    assert_eq!(read_skill_overrides_from_settings(r#"{"skillOverrides": {"a": "off", "b": "bogus"}}"#), None);
    let good = read_skill_overrides_from_settings(r#"{"skillOverrides": {"a": "off"}}"#).unwrap();
    assert!(!good["a"].enabled);
    let user_only = read_skill_overrides_from_settings(r#"{"skillOverrides": {"a": "user-invocable-only"}}"#).unwrap();
    assert_eq!(user_only["a"], SkillOverride { enabled: true, user_invocation_only: true });
}

fn dispatch(prompt: &str) -> Option<(Option<String>, String)> {
    let known = ["deploy", "review", "pdf"].map(str::to_owned).into_iter().collect();
    plan_claude_skill_dispatch(prompt, &known).map(|plan| (plan.leading_text, plan.command_text))
}
fn plan(leading: Option<&str>, command: &str) -> Option<(Option<String>, String)> {
    Some((leading.map(str::to_owned), command.to_owned()))
}

/// "rewrites the LAST known mention into a trailing /name block"
#[test]
fn rewrites_the_last_known_mention_into_a_trailing_name_block() {
    assert_eq!(dispatch("please $deploy the app now"), plan(Some("please"), "/deploy the app now"));
}

/// "opens the command block when the mention starts the prompt"
#[test]
fn opens_the_command_block_when_the_mention_starts_the_prompt() {
    assert_eq!(dispatch("$deploy staging"), plan(None, "/deploy staging"));
}

/// "rewrites earlier mentions inline so the model can still start them"
#[test]
fn rewrites_earlier_mentions_inline() {
    assert_eq!(dispatch("first $review then $deploy"), plan(Some("first /review then"), "/deploy"));
    // Multi-byte text around the mentions, and one mention right after another.
    assert_eq!(dispatch("😀\u{a0}€review\n$pdf ñ $deploy\n🚀 "), plan(Some("😀\u{a0}/review\n/pdf ñ"), "/deploy\n🚀"));
}

/// "leaves an unknown mention literal — a $HOME in prose is not a command"
#[test]
fn leaves_an_unknown_mention_literal() {
    assert_eq!(dispatch("set $HOME to /tmp"), None);
    assert_eq!(dispatch("costs $5k this month"), None);
}

/// Not in the TS suite: what counts as a mention, read off `planClaudeSkillDispatch` under Node 24.
#[test]
fn a_mention_stands_alone_and_names_a_known_skill_whole() {
    let known: IndexSet<String> = ["a", "b.c:d", "5x"].map(str::to_owned).into_iter().collect();
    let dispatch = |prompt: &str| {
        plan_claude_skill_dispatch(prompt, &known).map(|plan| (plan.leading_text, plan.command_text))
    };
    assert_eq!(dispatch("$a $b.c:d"), plan(Some("/a"), "/b.c:d"));
    assert_eq!(dispatch(" $a"), plan(None, "/a"));
    assert_eq!(dispatch("£a\r\n\r\n"), plan(None, "/a"));
    assert_eq!(dispatch("$5x"), plan(None, "/5x"));
    assert_eq!(dispatch("$a\n\n $a  tail \n"), plan(Some("/a"), "/a  tail"));
    for prompt in ["$A", "x$a", "$a, b", "$b.c:d."] {
        assert_eq!(dispatch(prompt), None, "{prompt}");
    }
}
