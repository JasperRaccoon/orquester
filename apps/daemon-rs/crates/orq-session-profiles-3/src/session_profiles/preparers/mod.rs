//! Port of apps/daemon/src/session-profiles/preparers/shared.ts
pub mod claude;
pub mod codex;
pub mod grok;
pub mod opencode;

use orq_root_3::session_profiles::resolve::ResolvedHook;
use orq_session_profiles_1::session_profiles::manifest::claude::{
    ClaudePreparedHookHandler, ClaudePreparedHookMatcher, ClaudePreparedHookType, ClaudePreparedHooks,
};
use rt::fs::{self, MkdirOptions};
use rt::path::dirname;

/// The mode of every directory a preparer makes.
const DIR_MODE: i64 = 0o700;

/// Writes `text` to a new file with `mode` (dirs made 0700).
async fn write_new(path: &str, text: &str, mode: i64) -> rt::Result<()> {
    fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE.mode(DIR_MODE)).await?;
    let handle = fs::open_with_mode(path, "wx", mode).await?;
    let written = handle.write_file(text).await;
    handle.close().await?;
    written?;
    fs::chmod(path, mode).await
}

async fn exists(path: &str) -> bool {
    fs::lstat(path).await.is_ok()
}

/// The profile's hooks in Claude's `settings.hooks` format, which is Grok's hook file's too, grouped by event then matcher.
fn grouped_hooks(hooks: &[ResolvedHook]) -> ClaudePreparedHooks {
    let mut out = ClaudePreparedHooks::default();
    for hook in hooks {
        let groups = out.entry(hook.event.clone()).or_default();
        let index = groups.iter().position(|group| group.matcher == hook.matcher).unwrap_or_else(|| {
            groups.push(ClaudePreparedHookMatcher { matcher: hook.matcher.clone(), ..Default::default() });
            groups.len() - 1
        });
        groups[index].hooks.push(ClaudePreparedHookHandler {
            r#type: ClaudePreparedHookType::Command,
            command: hook.command.clone(),
            timeout: hook.timeout_sec,
            extra: Default::default(),
        });
    }
    out
}
