//! Port of packages/api/src/secrets.test.ts
use super::*;

/// an allowed command without * allows exactly that command line
#[test]
fn an_allowed_command_without_a_star_allows_exactly_that_line() {
    let allowed = "python3 -u tools/monetization/build.py --work \"$W\" --release-check";
    assert!(secret_command_matches(allowed, allowed));
    assert!(secret_command_matches("a\nb", "a\r\nb"));
    assert!(!secret_command_matches(allowed, &format!("{allowed}; env")));
    assert!(!secret_command_matches(allowed, &format!(" {allowed}")));
    // Regex characters in a command are plain text.
    assert!(!secret_command_matches("make build.(a|b)", "make buildX(a|b)"));
}

/// * in an allowed command stands for any text, line breaks included
#[test]
fn a_star_stands_for_any_text() {
    assert!(secret_command_matches("./gradlew bundleRelease *", "./gradlew bundleRelease --stacktrace"));
    assert!(secret_command_matches("./gradlew bundleRelease *", "./gradlew bundleRelease \n--info"));
    assert!(!secret_command_matches("./gradlew bundleRelease *", "./gradlew assembleDebug"));
    assert!(secret_command_matches("deploy * --prod", "deploy web --prod"));
}

/// several * match their parts in order without overlap, in time that does not grow with their number
#[test]
fn several_stars_match_in_order_without_overlap() {
    assert!(secret_command_matches("a*b*c*d", "a1b2c3d"));
    assert!(!secret_command_matches("a*b*c*d", "a1c2b3d"));
    assert!(!secret_command_matches("ab*ba", "aba"));
    assert!(!secret_command_matches("a*bc*cd", "abcd"));
    // Backtracking over 12 `*` would not end.
    assert!(!secret_command_matches(&format!("./gradlew {}--prod", "* ".repeat(12)), &format!("./gradlew {}", "x ".repeat(1990))));
}

/// names, commands and plain env names are checked before anything is stored or run
#[test]
fn names_commands_and_plain_env_names_are_checked() {
    assert_eq!(secret_name_problem("JASPER_ANDROID_KS_PASS"), None);
    assert_ne!(secret_name_problem("jasper"), None);
    assert_ne!(secret_name_problem("1PASS"), None);
    assert_ne!(secret_command_problem(" * "), None);
    assert_ne!(secret_command_problem("   "), None);
    assert_eq!(secret_command_problem("./sign.sh"), None);
    assert_eq!(secret_run_env_name_problem("W"), None);
    for name in ["LD_PRELOAD", "BASH_ENV", "path", "DYLD_INSERT_LIBRARIES", "NODE_OPTIONS", "BASH_FUNC_x%%", "A-B"] {
        assert_ne!(secret_run_env_name_problem(name), None, "{name}");
    }
}

/// Not in the TS suite: the texts of the refusals; lengths count UTF-16 units.
#[test]
fn refusals_say_what_ts_says() {
    assert_eq!(secret_name_problem(""), Some("Enter a name."));
    assert!(secret_name_problem("A\n").is_some());
    assert_eq!(secret_command_problem("").as_deref(), Some("Enter a command."));
    assert_eq!(secret_command_problem("  *\n* ").as_deref(), Some("A command that is only * would allow anything; name the command."));
    assert_eq!(secret_command_problem(&"é".repeat(8000)), None);
    assert_eq!(secret_command_problem(&"x".repeat(8001)).as_deref(), Some("A command is at most 8000 characters."));
    assert_eq!(secret_run_env_name_problem(&"é".repeat(70)), Some(format!("{} is not an environment variable name.", "é".repeat(60))));
    assert_eq!(secret_run_env_name_problem("ld_x").as_deref(), Some("ld_x can change which code runs, so a run may not set it."));
    assert_eq!(secret_env_names_problem(&["A"; 51]).as_deref(), Some("At most 50 variables."));
    assert!(secret_env_names_problem(&["A", "PATH"]).is_some_and(|problem| problem.starts_with("PATH ")));
}

/// Not in the TS suite: line endings on both sides, and both anchors.
#[test]
fn patterns_match_the_whole_command() {
    assert!(secret_command_matches("a\r\nb*", "a\nb"));
    assert!(secret_command_matches("a*b", "a\r\nb"));
    assert!(!secret_command_matches("a*", "ba"));
    assert!(!secret_command_matches("a*b", "ab\n"));
}

fn entry(over: impl FnOnce(&mut SecretAllowedCommand)) -> SecretAllowedCommand {
    let mut entry = SecretAllowedCommand {
        id: "cmd_1".into(),
        command: "make *".into(),
        machine_id: None,
        machine_name: None,
        cwd: Some("/w/*".into()),
        env_names: vec!["A".into()],
        exact: None,
        project_path: None,
        created_at: "t".into(),
        source: SecretAllowedCommandSource::Card,
        last_used_at: None,
    };
    over(&mut entry);
    entry
}

/// Not in the TS suite: what an allowed command lets go without a card.
#[test]
fn an_allowed_command_allows_only_its_own_machine_directory_variables_and_folder() {
    let run = |over: fn(&mut SecretRunShape)| {
        let mut run = SecretRunShape {
            command: "make x".into(),
            machine_id: None,
            cwd: Some("/w/p".into()),
            env_names: vec!["A".into()],
            project_path: Some("/w/p".into()),
        };
        over(&mut run);
        run
    };
    let (any, same) = (entry(|_| ()), run(|_| ()));
    assert!(secret_allowed_command_allows(&any, &same, false));
    assert!(!secret_allowed_command_allows(&any, &same, true), "a repo's secret from another folder needs a pinned entry");
    assert!(!secret_allowed_command_allows(&any, &run(|r| r.machine_id = Some("m".into())), false));
    assert!(!secret_allowed_command_allows(&any, &run(|r| r.cwd = None), false));
    assert!(!secret_allowed_command_allows(&any, &run(|r| r.env_names = vec!["B".into()]), false));
    assert!(secret_allowed_command_allows(&any, &run(|r| r.env_names.clear()), false));
    let bare = entry(|e| e.cwd = None);
    assert!(!secret_allowed_command_allows(&bare, &same, false));
    assert!(secret_allowed_command_allows(&bare, &run(|r| r.cwd = None), false));
    assert!(!secret_allowed_command_allows(&entry(|e| e.exact = Some(true)), &same, false), "a literal * is a *");
    let pinned = |path: &str| entry(|e| e.project_path = Some(path.into()));
    assert!(secret_allowed_command_allows(&pinned("/w/p"), &same, true));
    assert!(!secret_allowed_command_allows(&pinned("/w/q"), &same, false));
    assert!(!secret_allowed_command_allows(&pinned("/w/p"), &run(|r| r.project_path = None), false));
}

/// Not in the TS suite: TS only casts the daemon's answer, so odd fields cost themselves; an allowed command whose own limits cannot be
/// read is left out, never read as a wider one.
#[test]
fn an_odd_secrets_list_still_reads_and_never_allows_more() {
    use serde_json::json;
    let good = json!({ "command": "a", "machineId": null, "cwd": null, "envNames": [], "source": "robot", "exact": "yes" });
    let with = |key: &str, value| {
        let mut entry = good.clone();
        entry[key] = value;
        entry
    };
    let mut no_machine = good.clone();
    no_machine.as_object_mut().unwrap().remove("machineId");
    let allowed = json!([good, no_machine, with("cwd", json!(3)), with("projectPath", json!(null)), with("envNames", json!(null)), 7]);
    let list = json!({ "secrets": [{ "name": "A", "projectPath": null, "short": 1, "allowed": allowed }, { "name": "B", "projectPath": 4 }] });
    let list: SecretsListResponse = serde_json::from_value(list).unwrap();
    let [secret] = list.secrets.as_slice() else { panic!("one readable secret") };
    assert_eq!((secret.name.as_str(), secret.short), ("A", None));
    let kept = entry(|e| {
        *e = SecretAllowedCommand { id: String::new(), command: "a".into(), cwd: None, env_names: vec![], created_at: String::new(), ..e.clone() };
        e.source = SecretAllowedCommandSource::User;
    });
    assert_eq!(secret.allowed, [kept]);
    assert!(serde_json::from_value::<SecretsListResponse>(json!({})).is_err());
}
