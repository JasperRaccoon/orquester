//! Port of packages/api/src/secrets.test.ts
use super::*;

/// an allowed command without * allows exactly that command line
#[test]
fn an_allowed_command_without_a_star_allows_exactly_that_line() {
    let allowed = "python3 -u tools/monetization/build.py --work \"$W\" --release-check";
    assert!(secret_command_matches(allowed, allowed));
    assert!(secret_command_matches(allowed, &allowed.replace('\n', "\r\n")));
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
