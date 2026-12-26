//! Port of apps/daemon/src/session-profiles/contributions/grok.test.ts
use super::{GrokLaunchContribution, GrokLaunchContributionContext, GrokLaunchContributionProfile, grok_profile_launch_contribution};
use rt::Env;

const PREPARED_DIR: &str = "/appdir/daemon/session-profiles/prepared/p1/grok/shared/v-1";

fn context(account_home: Option<&str>) -> GrokLaunchContributionContext {
    GrokLaunchContributionContext {
        profile: GrokLaunchContributionProfile { prepared_dir: PREPARED_DIR.to_owned() },
        account_home: account_home.map(str::to_owned),
    }
}

/// points GROK_HOME (and the thread's home) at the prepared dir and GROK_AUTH_PATH at the account's auth.json
#[test]
fn points_grok_home_at_the_prepared_dir_and_auth_path_at_the_accounts_auth_json() {
    let account_home = "/appdir/daemon/agent-accounts/grok/a1/home";
    let auth_path = format!("{account_home}/auth.json");
    let env = [
        ("GROK_HOME", PREPARED_DIR),
        ("GROK_AUTH_PATH", &auth_path),
        ("GROK_CLAUDE_RULES_ENABLED", "false"),
        ("GROK_CLAUDE_AGENTS_ENABLED", "false"),
        ("GROK_CLAUDE_MCPS_ENABLED", "false"),
        ("GROK_CLAUDE_HOOKS_ENABLED", "false"),
        ("GROK_CURSOR_RULES_ENABLED", "false"),
        ("GROK_CURSOR_AGENTS_ENABLED", "false"),
        ("GROK_CURSOR_MCPS_ENABLED", "false"),
        ("GROK_CURSOR_HOOKS_ENABLED", "false"),
        ("GROK_CURSOR_SKILLS_ENABLED", "false"),
    ];
    let env: Env = env.into_iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
    assert_eq!(
        grok_profile_launch_contribution(&context(Some(account_home))).unwrap(),
        GrokLaunchContribution { env, home_path: PREPARED_DIR.to_owned() }
    );
}

/// refuses an unknown account home, or one inside the profile
#[test]
fn refuses_an_unknown_account_home_or_one_inside_the_profile() {
    let inside = format!("{PREPARED_DIR}/x");
    for (account_home, why) in [
        (None, "not known"),
        (Some("relative/home"), "not known"),
        (Some(PREPARED_DIR), "inside the prepared profile"),
        (Some(inside.as_str()), "inside the prepared profile"),
    ] {
        let error = grok_profile_launch_contribution(&context(account_home)).unwrap_err();
        assert!(error.message().contains(why), "{account_home:?}: {}", error.message());
    }
}
