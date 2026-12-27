//! Port of apps/daemon/src/session-launch-env.test.ts
use super::*;
use rt::process::{self, ExecFileOptions};

/// What a node child prints, run through the launch script with `ANTHROPIC_API_KEY` in the environment it inherits and unset.
async fn launched(script: &str, args: &[&str], env: &Env) -> Value {
    let args = ["-e", script].iter().chain(args).map(|&arg| arg.to_owned()).collect();
    let child = LaunchCommand { bin: process::node_path(), args };
    let launch = write_addon_env_launch_script(child, env, &["ANTHROPIC_API_KEY".to_owned()]).await.unwrap();
    let mut inherited = rt::env::all();
    inherited.insert("ANTHROPIC_API_KEY".to_owned(), "inherited-secret".to_owned());
    let done = process::exec_file(&launch.bin, &launch.args, ExecFileOptions { env: Some(inherited), ..Default::default() }).await;
    launch.cleanup().await.unwrap();
    json::parse(&done.unwrap().stdout).unwrap()
}

/// "launcher child receives env overrides, removals and literal arguments"
#[rt::test]
async fn the_child_receives_overrides_removals_and_literal_arguments() {
    let script = "process.stdout.write(JSON.stringify({ home: process.env.CLAUDE_CONFIG_DIR, key: process.env.ANTHROPIC_API_KEY, args: process.argv.slice(1) }))";
    let env = Env::from([("CLAUDE_CONFIG_DIR".to_owned(), "/x/home with 'quotes'".to_owned())]);
    let seen = launched(script, &["a b", "$(echo injected)"], &env).await;
    assert_eq!(seen, json!({ "home": "/x/home with 'quotes'", "args": ["a b", "$(echo injected)"] }));
}

/// "launcher removes inherited credentials even without env overrides"
#[rt::test]
async fn inherited_credentials_are_removed_without_overrides() {
    let script = "process.stdout.write(JSON.stringify({ key: process.env.ANTHROPIC_API_KEY }))";
    assert_eq!(launched(script, &[], &Env::new()).await, json!({}));
}
