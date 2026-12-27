//! Port of apps/daemon/src/session-initial-command.test.ts
//!
//! `initial_command` against a REAL PTY: nothing between the daemon and the shell can drop it, so a fake pty would test the wrong thing.
use super::*;
use rt::testing::temp_dir;

/// A registry of one entry, and the entry the session tests launch: `/bin/sh` with `args`.
pub(super) struct OneEntry(pub RegistryEntry);
impl SessionRegistry for OneEntry {
    fn get(&self, id: &str) -> Option<RegistryEntry> {
        (id == self.0.id).then(|| self.0.clone())
    }
}
impl OneEntry {
    pub fn sh(args: &[&str]) -> Self {
        Self(RegistryEntry {
            id: "sh".to_owned(),
            name: "sh".to_owned(),
            kind: RegistryKind::Shell,
            bin: vec!["/bin/sh".to_owned()],
            args: Some(args.iter().map(|&arg| arg.to_owned()).collect()),
            enabled: true,
            resolved_bin: Some("/bin/sh".to_owned()),
            ..Default::default()
        })
    }
}
/// A session of it in `root`.
pub(super) fn sh_in(root: &str) -> CreateSessionRequest {
    CreateSessionRequest { ref_id: "sh".to_owned(), project_path: Some(root.to_owned()), cwd: Some(root.to_owned()), ..Default::default() }
}

/// Wait until the session has printed `text`.
async fn output_contains(manager: &LocalSessionManager, id: &str, text: &str) {
    let printed = async {
        while !manager.buffer(id).contains(text) {
            let output = Deferred::new();
            let resolve = output.clone();
            manager.lifecycle().output.once(move |_| {
                resolve.resolve(());
            });
            output.promise().await;
        }
    };
    assert!(rt::time::timeout(10_000, printed).await.is_some(), "no {text:?} in {:?}", manager.buffer(id));
}

/// "initialCommand is typed into the fresh PTY and run by the shell"
#[rt::test]
async fn it_is_typed_into_the_fresh_pty_and_run_by_the_shell() {
    let root = temp_dir("orquester-initial-command-");
    let manager = LocalSessionManager::new(Rc::new(OneEntry::sh(&[])), SessionManagerOptions::default(), None);
    // No client involvement at all: create returns and the command is already on its way.
    let request = CreateSessionRequest { initial_command: Some("printf 'orq-typed-%s\\n' ok".to_owned()), ..sh_in(&root) };
    let session = manager.create(request).await.unwrap();
    output_contains(&manager, &session.id, "orq-typed-ok").await;
    // Typed, not executed out-of-band: the shell echoed the source line too.
    assert!(manager.buffer(&session.id).contains("printf 'orq-typed-%s"));
    manager.close_all();
}

/// "a blank initialCommand writes nothing to the PTY"
#[rt::test]
async fn a_blank_one_writes_nothing() {
    let root = temp_dir("orquester-initial-command-blank-");
    // An entry that echoes back the first line it is given: a bare "\n" would still satisfy `read` and print an empty READ[].
    let echo_once = OneEntry::sh(&["-c", "IFS= read -r line; printf 'READ[%s]\\n' \"$line\""]);
    let manager = LocalSessionManager::new(Rc::new(echo_once), SessionManagerOptions::default(), None);
    let blank = manager.create(CreateSessionRequest { initial_command: Some("   ".to_owned()), ..sh_in(&root) }).await.unwrap();
    // The next line must be the first one read: a queued blank command would consume the read before this sentinel.
    manager.input(&blank.id, "sentinel\r");
    output_contains(&manager, &blank.id, "READ[").await;
    let printed = manager.buffer(&blank.id);
    assert!(printed.contains("READ[sentinel]"), "the sentinel was the first line the program read: {printed:?}");
    assert!(!printed.contains("READ[]"));
    manager.close_all();
}
