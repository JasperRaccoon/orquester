//! Port of apps/daemon/src/boxes/sync/transcripts.test.ts
use super::super::testing::{MappedBoxConnection, MappedBoxConnectionOptions, fake_box_hub, mapped_box_connection};
use super::*;
use rt::fs::{MkdirOptions, sync as fs};
use rt::path::join;
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir, write as put};
use rt::uri::encode_uri_component;
use serde_json::json;

fn read(path: &str) -> String {
    fs::read_file_to_string(path).unwrap()
}
fn exists(path: &str) -> bool {
    fs::lstat(path).is_ok()
}
fn mkdir(path: &str) {
    fs::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}
fn is_link(path: &str) -> bool {
    fs::lstat(path).unwrap().is_symbolic_link()
}
/// The transcript line `n`.
fn line(n: i64) -> String {
    format!("{}\n", rt::json::stringify(&json!({ "type": "user", "n": n, "text": "x".repeat(40) })))
}
fn lines(numbers: &[i64]) -> String {
    numbers.iter().map(|n| line(*n)).collect()
}
fn size(numbers: &[i64]) -> Option<i64> {
    Some(lines(numbers).len() as i64)
}
fn signal() -> AbortSignal {
    AbortSignal::never()
}

#[derive(Clone, Debug, PartialEq)]
struct BoxRead {
    path: String,
    offset: Option<i64>,
    length: Option<i64>,
}
struct Import {
    cwd: String,
    content: String,
}
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

/// Records every box read (path, offset, length).
fn record_reads(connection: &MappedBoxConnection) -> Rc<RefCell<Vec<BoxRead>>> {
    let reads: Rc<RefCell<Vec<BoxRead>>> = Rc::default();
    let (log, original) = (reads.clone(), connection.read_file.borrow().clone());
    *connection.read_file.borrow_mut() = Rc::new(move |path, options| {
        log.borrow_mut().push(BoxRead { path: path.clone(), offset: options.offset, length: options.length });
        original(path, options)
    });
    reads
}
/// A host `opencode`: `export` answers a session with these messages, `import` is recorded.
fn host_opencode(imports: &Rc<RefCell<Vec<Import>>>, messages: Value) -> HostRunner {
    let imports = imports.clone();
    Rc::new(move |_command, args, options| {
        let (imports, messages) = (imports.clone(), messages.clone());
        Box::pin(async move {
            let stdout = if args[0] == "export" {
                rt::json::stringify(&json!({ "info": { "id": args[1] }, "messages": messages }))
            } else {
                imports.borrow_mut().push(Import { cwd: options.cwd, content: read(&args[1]) });
                String::new()
            };
            Ok(HostRunResult { code: Some(0), stdout: stdout.into(), stderr: String::new() })
        })
    })
}

struct Fixture {
    _dir: TempDir,
    base: String,
    home: String,
    shared: String,
    cwd: String,
    connection: Rc<MappedBoxConnection>,
    reads: Rc<RefCell<Vec<BoxRead>>>,
    imports: Rc<RefCell<Vec<Import>>>,
    warnings: Rc<Warnings>,
    sync: Rc<BoxTranscriptSyncService>,
}
fn fixture() -> Fixture {
    fixture_with(None, |_| IndexMap::new())
}
fn fixture_with(paths: Option<BoxPathMap>, realpaths: impl FnOnce(&str) -> IndexMap<String, String>) -> Fixture {
    let dir = temp_dir("orq-transcripts-");
    let base = fs::realpath(&dir).unwrap();
    let home = join(&[&base, "app", "agent-accounts", "claude", "a1", "home"]);
    let shared = join(&[&base, "host", ".claude", "projects"]);
    let cwd = join(&[&base, "w", "proj"]);
    for path in [&home, &shared, &cwd] {
        mkdir(path);
    }
    // Like sync_account_home: the account's projects/ is the shared one.
    fs::symlink(&shared, &join(&[&home, "projects"])).unwrap();
    let connection = mapped_box_connection(MappedBoxConnectionOptions {
        box_id: "b1".to_owned(),
        box_root: join(&[&base, "box"]),
        paths,
        realpaths: realpaths(&cwd),
        ..Default::default()
    });
    mkdir(&connection.local(&cwd));
    let reads = record_reads(&connection);
    let (imports, warnings) = (Rc::default(), Rc::<Warnings>::default());
    let hub = fake_box_hub([connection.clone() as Rc<dyn BoxConnection>]);
    let mut options = BoxTranscriptSyncOptions::new(join(&[&base, "app"]), hub);
    options.run_host = Some(host_opencode(&imports, json!([{ "host": true }])));
    options.logger = Some(warnings.clone());
    let sync = BoxTranscriptSyncService::new(options);
    Fixture { _dir: dir, base, home, shared, cwd, connection, reads, imports, warnings, sync }
}
impl Fixture {
    /// A request of the fixture's Claude account.
    fn claude(&self, session_ref: Option<&str>) -> TranscriptRequest {
        self.request(BoxSyncAgent::Claude, &self.home, session_ref)
    }
    fn request(&self, agent: BoxSyncAgent, config_root: &str, session_ref: Option<&str>) -> TranscriptRequest {
        TranscriptRequest { agent, config_root: config_root.to_owned(), cwd: self.cwd.clone(), session_ref: session_ref.map(str::to_owned) }
    }
    async fn pull(&self, request: &TranscriptRequest) {
        self.sync.pull_after_turn("b1", request, signal()).await.unwrap();
    }
    async fn push(&self, request: &TranscriptRequest) {
        self.sync.push_for_resume("b1", request, signal()).await.unwrap();
    }
    /// Claude's folder of the cwd, as a config-root path (the box spells it so).
    fn dir(&self) -> String {
        join(&[&self.home, "projects", &claude_project_dir_name(&self.cwd)])
    }
    /// The same folder in the host's shared history.
    fn host_dir(&self) -> String {
        join(&[&self.shared, &claude_project_dir_name(&self.cwd)])
    }
    fn local(&self, parts: &[&str]) -> String {
        self.connection.local(&join(parts))
    }
    /// The first box read of a path this matches.
    #[track_caller]
    fn first_read(&self, matches: impl Fn(&str) -> bool) -> BoxRead {
        self.reads.borrow().iter().find(|read| matches(&read.path)).expect("the box file was read").clone()
    }
    fn warned(&self, text: &str) -> bool {
        self.warnings.0.borrow().iter().any(|message| message.contains(text))
    }
}

/// Claude: new transcripts and sidecars land at the identical host path, through the shared projects link
#[rt::test]
async fn claude_new_transcripts() {
    assert_eq!(claude_project_dir_name("/work/repo.name_1"), "-work-repo-name-1");
    let f = fixture();
    let dir = f.dir();
    put(&f.local(&[&dir, "s1.jsonl"]), &lines(&[1, 2]));
    put(&f.local(&[&dir, "s1", "subagents", "agent-a.jsonl"]), &line(9));
    put(&f.local(&[&dir, "s1", "tool-results", "r1.txt"]), "output");
    put(&f.local(&[&dir, "s1", "tool-results", "token.json"]), "never");
    put(&f.local(&[&dir, "other.jsonl"]), &line(5));
    f.pull(&f.claude(Some("s1"))).await;

    let host_dir = f.host_dir();
    assert_eq!(read(&join(&[&host_dir, "s1.jsonl"])), lines(&[1, 2]));
    assert_eq!(read(&join(&[&host_dir, "s1", "subagents", "agent-a.jsonl"])), line(9));
    assert_eq!(read(&join(&[&host_dir, "s1", "tool-results", "r1.txt"])), "output");
    assert!(!exists(&join(&[&host_dir, "s1", "tool-results", "token.json"])), "the deny list holds for transcripts too");
    assert!(!exists(&join(&[&host_dir, "other.jsonl"])), "only the session's files");
    assert!(is_link(&join(&[&f.home, "projects"])));
}

/// append-only transcripts move only their new tail; a rewrite moves the whole file; a shorter copy never replaces the host's
#[rt::test]
async fn append_only_tail() {
    let f = fixture();
    let host_file = join(&[&f.dir(), "s1.jsonl"]);
    let box_file = f.connection.local(&host_file);
    let request = f.claude(Some("s1"));

    put(&box_file, &lines(&[1, 2]));
    f.pull(&request).await;
    assert_eq!(read(&host_file), lines(&[1, 2]));

    // Unchanged: nothing is read.
    f.reads.borrow_mut().clear();
    f.pull(&request).await;
    assert_eq!(f.reads.borrow().len(), 0);

    // Appended: only the tail.
    put(&box_file, &lines(&[1, 2, 3]));
    f.pull(&request).await;
    assert_eq!(read(&host_file), lines(&[1, 2, 3]));
    let tail: Vec<BoxRead> = f.reads.borrow().iter().filter(|read| read.path == host_file).cloned().collect();
    assert_eq!(tail, [BoxRead { path: host_file.clone(), offset: size(&[1, 2]), length: size(&[3]) }]);

    // Earlier bytes rewritten (and grown): whole file.
    f.reads.borrow_mut().clear();
    let rewritten = lines(&[7, 2, 3, 4]);
    put(&box_file, &rewritten);
    f.pull(&request).await;
    assert_eq!(read(&host_file), rewritten);
    assert_eq!(f.first_read(|path| path == host_file).offset, None, "read from the start");

    // Shrunk: the host keeps the longer transcript.
    put(&box_file, &line(7));
    f.pull(&request).await;
    assert_eq!(read(&host_file), rewritten);

    // Same size, different bytes: whole file.
    let same_size = lines(&[8, 2, 3, 4]);
    put(&box_file, &same_size);
    f.pull(&request).await;
    assert_eq!(read(&host_file), same_size);
}

/// A second account whose home links the same shared history, as `sync_account_home` makes it.
fn second_account(f: &Fixture) -> String {
    let home = join(&[&f.base, "app", "agent-accounts", "claude", "a2", "home"]);
    mkdir(&home);
    fs::symlink(&f.shared, &join(&[&home, "projects"])).unwrap();
    home
}
struct RoundTrip {
    host_file: String,
    conversation: String,
    back_on_first: String,
}
/// Turn 1 on the first account, whose CLI adds a row after the mirror; turns on the second; the limit moves the chat back.
async fn account_round_trip(f: &Fixture, home2: &str) -> RoundTrip {
    let dir = claude_project_dir_name(&f.cwd);
    let host_file = join(&[&f.shared, &dir, "s1.jsonl"]);
    let first = f.claude(Some("s1"));
    let second = f.request(BoxSyncAgent::Claude, home2, Some("s1"));
    let box_first = f.local(&[&f.home, "projects", &dir, "s1.jsonl"]);
    let box_second = f.local(&[home2, "projects", &dir, "s1.jsonl"]);
    put(&box_first, &line(1));
    f.pull(&first).await;
    put(&box_first, &lines(&[1, 100]));
    f.push(&second).await;
    let conversation = read(&box_second) + &lines(&[2, 3, 4]);
    put(&box_second, &conversation);
    f.pull(&second).await;
    f.push(&first).await;
    RoundTrip { host_file, conversation, back_on_first: box_first }
}

/// a chat back on an account it used earlier resumes the whole conversation
#[rt::test]
async fn back_on_earlier_account() {
    let f = fixture();
    let home2 = second_account(&f);
    let trip = account_round_trip(&f, &home2).await;
    let resumed = read(&trip.back_on_first);
    assert!(resumed.contains(&line(4)), "the box copy the CLI resumes has the last turn");
    put(&trip.back_on_first, &(resumed + &line(5)));
    f.pull(&f.claude(Some("s1"))).await;
    let host = read(&trip.host_file);
    let kept = host.contains(&line(4)) && host.ends_with(&line(5)) && host.len() > trip.conversation.len();
    assert!(kept, "and the host keeps it");
}

/// on a box where history stays per account, an account's old copy is replaced by the host's
#[rt::test]
async fn per_account_old_copy_replaced() {
    let f = fixture();
    let home2 = second_account(&f);
    let request = f.connection.request.borrow().clone();
    *f.connection.request.borrow_mut() = Rc::new(move |method, params, options| {
        if method == "proc.list" {
            return Box::pin(async { Ok(json!([{ "procId": "agent-claude-other-1", "running": true }])) });
        }
        request(method, params, options)
    });
    // A real dir holds the first account's copy, so a running CLI keeps it from being merged.
    let trip = account_round_trip(&f, &home2).await;
    assert!(!is_link(&f.local(&[&f.home, "projects"])));
    assert_eq!(read(&trip.back_on_first), trip.conversation);
    assert_eq!(read(&trip.host_file), trip.conversation);
}

/// a box's per-account history merges into the shared dir, the longest transcript winning, and nothing is deleted
#[rt::test]
async fn per_account_history_merges() {
    let f = fixture();
    let home2 = second_account(&f);
    let dir = claude_project_dir_name(&f.cwd);
    let short_copy = f.local(&[&f.home, "projects", &dir, "s1.jsonl"]);
    let long_copy = f.local(&[&home2, "projects", &dir, "s1.jsonl"]);
    let only_here = f.local(&[&f.home, "projects", &dir, "only-here.jsonl"]);
    put(&short_copy, &line(1));
    put(&long_copy, &lines(&[1, 2, 3]));
    put(&only_here, &line(9));
    f.push(&f.claude(None)).await;
    f.push(&f.request(BoxSyncAgent::Claude, &home2, None)).await;
    assert!(is_link(&f.local(&[&f.home, "projects"])));
    assert!(is_link(&f.local(&[&home2, "projects"])));
    assert_eq!(read(&short_copy), lines(&[1, 2, 3]));
    assert_eq!(read(&long_copy), lines(&[1, 2, 3]));
    assert_eq!(read(&only_here), line(9));
    assert_eq!(read(&f.local(&[&home2, "projects.pre-share", &dir, "s1.jsonl"])), line(1), "the copy that lost is kept");
}

/// pushForResume copies the session's files into the box once
#[rt::test]
async fn push_for_resume_once() {
    let f = fixture();
    let host_dir = f.host_dir();
    put(&join(&[&host_dir, "s1.jsonl"]), &line(1));
    put(&join(&[&host_dir, "s1", "subagents", "agent-a.jsonl"]), &line(2));
    put(&join(&[&host_dir, "s2.jsonl"]), &line(3));
    let request = f.claude(Some("s1"));
    f.push(&request).await;
    let box_dir = f.connection.local(&f.dir());
    assert_eq!(read(&join(&[&box_dir, "s1.jsonl"])), line(1));
    assert_eq!(read(&join(&[&box_dir, "s1", "subagents", "agent-a.jsonl"])), line(2));
    assert!(!exists(&join(&[&box_dir, "s2.jsonl"])));
    let writes = f.connection.writes.borrow().len();
    f.push(&request).await;
    assert_eq!(f.connection.writes.borrow().len(), writes, "identical files are not sent again");
    // And the pull after the resumed turn moves only what the box appended.
    put(&join(&[&box_dir, "s1.jsonl"]), &lines(&[1, 4]));
    f.reads.borrow_mut().clear();
    f.pull(&request).await;
    assert_eq!(read(&join(&[&host_dir, "s1.jsonl"])), lines(&[1, 4]));
    assert_eq!(f.first_read(|path| path.ends_with("s1.jsonl")).offset, size(&[1]));
}

/// Claude's folder names of the cwd and of a worktree below it.
fn relocated_names(f: &Fixture) -> (String, String) {
    (claude_project_dir_name(&f.cwd), claude_project_dir_name(&join(&[&f.cwd, ".claude", "worktrees", "wt"])))
}

/// a session the CLI relocated into a worktree's folder mirrors from there, and the host's stale cwd copy goes
#[rt::test]
async fn relocated_session_mirrors() {
    let f = fixture();
    let (cwd_name, wt_name) = relocated_names(&f);
    // Mirrored before the move: the host's cwd folder holds the session as it was.
    put(&join(&[&f.shared, &cwd_name, "s1.jsonl"]), &line(1));
    put(&join(&[&f.shared, &cwd_name, "s2.jsonl"]), &line(7));
    // The CLI moved both sessions into the worktree's folder and wrote on there.
    let box_wt = f.local(&[&f.home, "projects", &wt_name]);
    put(&join(&[&box_wt, "s1.jsonl"]), &lines(&[1, 2, 3]));
    put(&join(&[&box_wt, "s1", "subagents", "agent-a.jsonl"]), &line(9));
    put(&join(&[&box_wt, "s2.jsonl"]), &lines(&[8, 2]));

    f.pull(&f.claude(Some("s1"))).await;
    assert_eq!(read(&join(&[&f.shared, &wt_name, "s1.jsonl"])), lines(&[1, 2, 3]));
    assert_eq!(read(&join(&[&f.shared, &wt_name, "s1", "subagents", "agent-a.jsonl"])), line(9));
    assert!(!exists(&join(&[&f.shared, &cwd_name, "s1.jsonl"])), "the host mirrors the move");

    // A host copy that is not where the box's copy began is never deleted.
    f.pull(&f.claude(Some("s2"))).await;
    assert_eq!(read(&join(&[&f.shared, &cwd_name, "s2.jsonl"])), line(7));
    assert!(f.warned("s2.jsonl"), "{:?}", f.warnings.0);
}

/// a resume never puts a stale cwd copy beside a relocated session; a fresh box gets the relocated one
#[rt::test]
async fn resume_of_relocated_session() {
    let f = fixture();
    let (cwd_name, wt_name) = relocated_names(&f);
    let request = f.claude(Some("s1"));
    // A host whose stale cwd copy survived (an older daemon mirrored only the cwd folder).
    let (stale, live) = (join(&[&f.shared, &cwd_name, "s1.jsonl"]), join(&[&f.shared, &wt_name, "s1.jsonl"]));
    put(&stale, &line(1));
    fs::utimes(&stale, 1_000, 1_000).unwrap();
    put(&live, &lines(&[1, 2]));
    fs::utimes(&live, 2_000, 2_000).unwrap();
    let box_cwd = f.local(&[&f.home, "projects", &cwd_name]);
    let box_wt = f.local(&[&f.home, "projects", &wt_name]);
    put(&join(&[&box_wt, "s1.jsonl"]), &lines(&[1, 2]));

    f.push(&request).await;
    assert!(!exists(&join(&[&box_cwd, "s1.jsonl"])), "the CLI would resume the stale copy");

    // A fresh box: the session goes where the CLI last wrote it, and only there.
    fs::rm(&box_wt, RmOptions::RECURSIVE_FORCE).unwrap();
    f.push(&request).await;
    assert_eq!(read(&join(&[&box_wt, "s1.jsonl"])), lines(&[1, 2]));
    assert!(!exists(&join(&[&box_cwd, "s1.jsonl"])));
}

/// macOS: a transcript folder named after the box's realpath maps to the host's folder
#[rt::test]
async fn macos_realpath_folder() {
    let f = fixture_with(None, |cwd| IndexMap::from([(cwd.to_owned(), format!("/private{cwd}"))]));
    let request = f.claude(Some("s1"));
    let real_name = claude_project_dir_name(&format!("/private{}", f.cwd));
    let real_file = f.local(&[&f.home, "projects", &real_name, "s1.jsonl"]);
    put(&real_file, &line(1));
    f.pull(&request).await;
    let host_file = join(&[&f.host_dir(), "s1.jsonl"]);
    assert_eq!(read(&host_file), line(1));
    assert!(!exists(&join(&[&f.shared, &real_name])));
    // A resume pushes into both spellings, so the CLI finds the session whichever it uses.
    put(&host_file, &lines(&[1, 2]));
    f.push(&request).await;
    assert_eq!(read(&real_file), lines(&[1, 2]));
    assert_eq!(read(&f.local(&[&f.dir(), "s1.jsonl"])), lines(&[1, 2]));
}

/// Windows: the box's C:\orq folder name maps back to the host's
#[rt::test]
async fn windows_folder_name() {
    let f = fixture_with(Some(BoxPathMap::WindowsPrefix { prefix: "C:\\orq".to_owned() }), |_| IndexMap::new());
    let box_cwd = format!("C:\\orq{}", f.cwd.replace('/', "\\"));
    put(&f.local(&[&f.home, "projects", &claude_project_dir_name(&box_cwd), "s1.jsonl"]), &line(1));
    f.pull(&f.claude(Some("s1"))).await;
    assert_eq!(read(&join(&[&f.host_dir(), "s1.jsonl"])), line(1));
    for read in f.reads.borrow().iter() {
        assert!(read.path.starts_with("C:\\orq\\"), "{}", read.path);
    }
}

/// a cwd name over 200 characters keeps the box's hashed folder name, away from another project with the same prefix
#[rt::test]
async fn long_cwd_name() {
    let f = fixture_with(None, |cwd| IndexMap::from([(cwd.to_owned(), format!("/private{cwd}"))]));
    let cwd = join(&[&f.cwd, &"x".repeat(200)]);
    let prefix = claude_project_dir_name(&cwd)[..200].to_owned();
    let real_prefix = claude_project_dir_name(&format!("/private{cwd}"))[..200].to_owned();
    let (mapped_name, real_name, other) = (format!("{prefix}-1dz4k7q"), format!("{prefix}-9w0e2rb"), format!("{prefix}-other"));
    put(&join(&[&f.shared, &other, "o1.jsonl"]), &line(9));
    let mapped = f.local(&[&f.home, "projects", &mapped_name, "s1.jsonl"]);
    let real = f.local(&[&f.home, "projects", &format!("{real_prefix}-9w0e2rb"), "s2.jsonl"]);
    put(&mapped, &line(1));
    put(&real, &line(2));
    let requests = ["s1", "s2"].map(|id| TranscriptRequest { cwd: cwd.clone(), ..f.claude(Some(id)) });
    for request in &requests {
        f.pull(request).await;
    }
    let mut folders = fs::readdir(&f.shared).unwrap();
    folders.sort();
    assert_eq!(folders, [mapped_name.clone(), real_name.clone(), other]);
    assert_eq!(read(&join(&[&f.shared, &mapped_name, "s1.jsonl"])), line(1));
    assert_eq!(read(&join(&[&f.shared, &real_name, "s2.jsonl"])), line(2));

    // A fresh box gets each session back where its CLI had it.
    fs::rm(&f.local(&[&f.home, "projects"]), RmOptions::RECURSIVE_FORCE).unwrap();
    for request in &requests {
        f.push(request).await;
    }
    assert_eq!(read(&mapped), line(1));
    assert_eq!(read(&real), line(2));
}

/// a short box name for a cwd over 200 characters mirrors into the host folder that already holds the session
#[rt::test]
async fn long_cwd_name_with_a_short_box_name() {
    let f = fixture_with(None, |cwd| IndexMap::from([(cwd.to_owned(), "/p".to_owned())]));
    let long = "x".repeat(190);
    let cwd = join(&[&f.cwd, &long]);
    let prefix = claude_project_dir_name(&cwd)[..200].to_owned();
    let (own, other) = (format!("{prefix}-1dz4k7q"), format!("{prefix}-other"));
    let box_dir = f.local(&[&f.home, "projects", &claude_project_dir_name(&format!("/p/{long}"))]);
    put(&join(&[&f.shared, &own, "s1.jsonl"]), &line(1));
    put(&join(&[&f.shared, &other, "o1.jsonl"]), &line(9));
    put(&join(&[&box_dir, "s1.jsonl"]), &lines(&[1, 2]));
    let request = |id: &str| TranscriptRequest { cwd: cwd.clone(), ..f.claude(Some(id)) };
    f.pull(&request("s1")).await;
    let mut folders = fs::readdir(&f.shared).unwrap();
    folders.sort();
    assert_eq!(folders, [own.clone(), other]);
    assert_eq!(read(&join(&[&f.shared, &own, "s1.jsonl"])), lines(&[1, 2]));

    // No host folder holds this one.
    put(&join(&[&box_dir, "s2.jsonl"]), &line(3));
    f.pull(&request("s2")).await;
    assert_eq!(fs::readdir(&f.shared).unwrap().len(), 3);
}

/// a pull fails when a dir of the session is closed to the box's agent; the rest is mirrored
#[rt::test]
async fn closed_session_dir_fails_the_pull() {
    let f = fixture();
    let folder = claude_project_dir_name(&f.cwd);
    let subagents = join(&[&f.home, "projects", &folder, "s1", "subagents"]);
    put(&f.local(&[&f.home, "projects", &folder, "s1.jsonl"]), &line(1));
    put(&f.local(&[&subagents, "agent-a.jsonl"]), &line(9));
    let (request, denied) = (f.connection.request.borrow().clone(), subagents.clone());
    f.connection.request.replace(Rc::new(move |method, params, options| {
        if method == "fs.readdir" && params["path"] == *denied {
            return Box::pin(async { Err(Error::new("permission denied").with_code("EACCES")) });
        }
        request(method, params, options)
    }));
    let error = f.sync.pull_after_turn("b1", &f.claude(Some("s1")), signal()).await.unwrap_err();
    assert_eq!(error.message(), format!("the box's agent may not read {subagents}"));
    assert_eq!(read(&join(&[&f.shared, &folder, "s1.jsonl"])), line(1));
}

/// a file the box's agent may not stat keeps the host's copy and fails the pull
#[rt::test]
async fn a_file_that_cannot_be_statted_keeps_the_hosts_copy() {
    let f = fixture();
    let dir = join(&[&f.home, "projects", &claude_project_dir_name(&f.cwd), "s1", "tool-results"]);
    let file = join(&[&dir, "r1.txt"]);
    put(&f.connection.local(&file), "result");
    f.sync.pull_after_turn("b1", &f.claude(Some("s1")), signal()).await.unwrap();
    let ask = f.connection.request.borrow().clone();
    f.connection.request.replace(Rc::new(move |method, params, options| {
        let refused = method == "fs.readdir" && params["path"] == *dir;
        let answer = ask(method, params, options);
        Box::pin(async move {
            let mut answer = answer.await?;
            for entry in answer.as_array_mut().filter(|_| refused).into_iter().flatten() {
                (entry["size"], entry["mtimeMs"], entry["closed"]) = (0.into(), 0.into(), true.into());
            }
            Ok(answer)
        })
    }));
    let error = f.sync.pull_after_turn("b1", &f.claude(Some("s1")), signal()).await.unwrap_err();
    assert_eq!(error.message(), format!("the box's agent may not read {file}"));
    assert_eq!(read(&file), "result");
}

/// Codex: rollouts of the thread mirror by tail; nothing else under the home moves
#[rt::test]
async fn codex_rollouts() {
    let f = fixture();
    let codex_home = join(&[&f.base, "app", "agent-accounts", "codex", "c1", "home"]);
    mkdir(&codex_home);
    let day = join(&[&codex_home, "sessions", "2026", "10", "20"]);
    let rollout = join(&[&day, "rollout-2026-10-20T01-00-00-th1.jsonl"]);
    let other = join(&[&day, "rollout-2026-10-20T02-00-00-th2.jsonl"]);
    put(&f.connection.local(&rollout), &line(1));
    put(&f.connection.local(&other), &line(2));
    put(&f.local(&[&codex_home, "state_5.sqlite"]), "db");
    let request = f.request(BoxSyncAgent::Codex, &codex_home, Some("th1"));
    f.pull(&request).await;
    assert_eq!(read(&rollout), line(1));
    assert!(!exists(&other));
    assert!(!exists(&join(&[&codex_home, "state_5.sqlite"])), "the state DB is never copied");
    put(&f.connection.local(&rollout), &lines(&[1, 3]));
    f.pull(&request).await;
    assert_eq!(read(&rollout), lines(&[1, 3]));
    // Without a session id, every changed rollout comes over.
    f.pull(&f.request(BoxSyncAgent::Codex, &codex_home, None)).await;
    assert_eq!(read(&other), line(2));
}

/// The fixture's Grok home and the dir of its session `g-1`.
fn grok_paths(f: &Fixture) -> (String, String) {
    let home = join(&[&f.base, "app", "agent-accounts", "grok", "g1", "home"]);
    let dir = join(&[&home, "sessions", &encode_uri_component(&f.cwd), "g-1"]);
    (home, dir)
}

/// Grok: the session dir under the URI-encoded cwd mirrors whole and by tail
#[rt::test]
async fn grok_session_dir() {
    let f = fixture();
    let (grok_home, dir) = grok_paths(&f);
    mkdir(&grok_home);
    let summary = join(&[&dir, "summary.json"]);
    put(&f.connection.local(&summary), r#"{"generated_title":"A"}"#);
    put(&f.local(&[&dir, "updates.jsonl"]), &line(1));
    let request = f.request(BoxSyncAgent::Grok, &grok_home, Some("g-1"));
    f.pull(&request).await;
    assert_eq!(read(&summary), r#"{"generated_title":"A"}"#);
    assert_eq!(read(&join(&[&dir, "updates.jsonl"])), line(1));
    let rewritten = f.connection.local(&summary);
    put(&rewritten, r#"{"generated_title":"B"}"#);
    // The same size: only its mtime tells, and two writes within one kernel tick share theirs.
    let later = rt::time::now_ms() / 1_000 + 10;
    fs::utimes(&rewritten, later, later).unwrap();
    f.pull(&request).await;
    assert_eq!(read(&summary), r#"{"generated_title":"B"}"#);
}

/// OpenCode: sessions travel as export/import in the project's cwd
#[rt::test]
async fn opencode_export_import() {
    let f = fixture();
    let script = join(&[&f.base, "fake-opencode.sh"]);
    let source = [
        "#!/bin/sh",
        r#"if [ "$2" = ses_mismatch ]; then printf '{"info":{"id":"ses_other"},"messages":[]}'; exit 0; fi"#,
        r#"if [ "$1" = export ]; then printf '{"info":{"id":"%s"},"messages":[{"box":true}]}' "$2"; exit 0; fi"#,
        r#"if [ "$1" = import ]; then cp "$2" "$PWD/imported.json"; exit 0; fi"#,
        "exit 2",
    ];
    // Another process writes it: a child forked by a parallel test would briefly hold our own write descriptor (ETXTBSY).
    let input = rt::process::SpawnSyncOptions { input: Some(source.join("\n").into_bytes()), ..Default::default() };
    rt::process::exec_file_sync("/bin/sh", &["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh", &script], input).unwrap();
    let hub = fake_box_hub([f.connection.clone() as Rc<dyn BoxConnection>]);
    let mut options = BoxTranscriptSyncOptions::new(join(&[&f.base, "app"]), hub);
    options.opencode = Some(OpencodeSyncOptions { box_command: Some(script), host_command: None });
    options.run_host = Some(host_opencode(&f.imports, json!([])));
    let sync = BoxTranscriptSyncService::new(options);
    let config = join(&[&f.base, "cfg"]);
    let request = f.request(BoxSyncAgent::Opencode, &config, Some("ses_1"));
    sync.pull_after_turn("b1", &request, signal()).await.unwrap();
    assert_eq!(f.imports.borrow().len(), 1);
    assert_eq!(f.imports.borrow()[0].cwd, f.cwd);
    let imported = rt::json::parse(&f.imports.borrow()[0].content).unwrap();
    assert_eq!(imported, json!({ "info": { "id": "ses_1" }, "messages": [{ "box": true }] }));

    sync.push_for_resume("b1", &request, signal()).await.unwrap();
    let in_box = rt::json::parse(&read(&join(&[&f.connection.local(&f.cwd), "imported.json"]))).unwrap();
    assert_eq!(in_box, json!({ "info": { "id": "ses_1" }, "messages": [] }));

    // An export naming another session is refused, never imported.
    let mismatch = f.request(BoxSyncAgent::Opencode, &config, Some("ses_mismatch"));
    let error = sync.pull_after_turn("b1", &mismatch, signal()).await.unwrap_err();
    assert!(error.to_string().contains("another session"), "{error}");
    assert_eq!(f.imports.borrow().len(), 1);
}

/// Every file and link under `dir` (recursive), except `skip`.
fn tree_of(dir: &str, skip: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in fs::readdir_types(dir).unwrap_or_default() {
        let path = join(&[dir, &entry.name]);
        if path == skip {
            continue;
        }
        if entry.is_directory() { out.extend(tree_of(&path, skip)) } else { out.push(path) }
    }
    out
}

/// A hostile box: `fs.readdir` of a dir also lists what `inject` returns for it, `fs.stat` of any path naming "evil" says it is a small file,
/// and reading one yields attacker bytes.
fn hostile_box(connection: &MappedBoxConnection, inject: impl Fn(&str) -> Vec<Value> + 'static) {
    let request = connection.request.borrow().clone();
    let inject = Rc::new(inject);
    *connection.request.borrow_mut() = Rc::new(move |method, params, options| {
        let path = params["path"].as_str().unwrap_or_default().to_owned();
        if method == "fs.stat" && path.contains("evil") {
            let stat = json!({ "path": path, "kind": "file", "size": 6, "mtimeMs": 1, "mode": 0o644, "identity": null });
            return Box::pin(async { Ok(stat) });
        }
        let (result, inject, listed) = (request(method.clone(), params, options), inject.clone(), method == "fs.readdir");
        Box::pin(async move {
            let mut result = result.await?;
            if listed {
                result.as_array_mut().unwrap().extend(inject(&path));
            }
            Ok(result)
        })
    });
    let read_file = connection.read_file.borrow().clone();
    *connection.read_file.borrow_mut() = Rc::new(move |path, options| {
        if path.contains("evil") {
            return Box::pin(async { Ok(Readable::from_chunks(["PWNED\n".as_bytes().to_vec()])) });
        }
        read_file(path, options)
    });
}
fn evil(name: &str, kind: &str) -> Value {
    json!({ "name": name, "kind": kind, "size": 6, "mtimeMs": 1 })
}

async fn traversal_names(session_ref: Option<&str>) {
    let f = fixture();
    let (host_dir, box_dir) = (f.host_dir(), f.dir());
    put(&f.local(&[&box_dir, "s1.jsonl"]), &line(1));
    put(&f.local(&[&box_dir, "s1", "subagents", "agent-a.jsonl"]), &line(2));
    let injected = Rc::new(RefCell::new(0));
    let (count, project_dir, sidecar_dir) = (injected.clone(), box_dir.clone(), join(&[&box_dir, "s1"]));
    hostile_box(&f.connection, move |dir| {
        let names = if dir == project_dir {
            vec![
                evil("..", "file"),
                // (Never more `..` than lead back to the test's own temp dir, even unfixed.)
                evil("../../../../evil-1.jsonl", "file"),
                evil("..", "dir"),
                evil(".", "file"),
                evil("", "file"),
                evil("s1.jsonl/../../evil-2.jsonl", "file"),
                evil("a\\..\\evil-3.jsonl", "file"),
                evil("evil\0.jsonl", "file"),
            ]
        } else if dir == sidecar_dir {
            vec![evil("..", "dir"), evil("../../../../evil-4.jsonl", "file"), evil("subagents/../../../evil-5.jsonl", "file")]
        } else {
            vec![]
        };
        *count.borrow_mut() += names.len();
        names
    });
    f.pull(&f.claude(session_ref)).await;
    assert!(*injected.borrow() >= 8, "the hostile listing was served");

    // The legit files arrived; nothing else exists anywhere on the host side.
    let (transcript, sidecar) = (join(&[&host_dir, "s1.jsonl"]), join(&[&host_dir, "s1", "subagents", "agent-a.jsonl"]));
    assert_eq!(read(&transcript), line(1));
    assert_eq!(read(&sidecar), line(2));
    let host = tree_of(&f.base, &join(&[&f.base, "box"]));
    let named: Vec<&String> = host.iter().filter(|path| path.contains("evil")).collect();
    assert_eq!(named, Vec::<&String>::new(), "no box-named traversal reached the host");
    let below = format!("{host_dir}/");
    let mut mirrored: Vec<String> = host.into_iter().filter(|path| path.starts_with(&below)).collect();
    rt::sort::sort(&mut mirrored);
    let mut expected = vec![sidecar, transcript];
    rt::sort::sort(&mut expected);
    assert_eq!(mirrored, expected);
}
/// a box listing with traversal names never writes outside the session dir (sessionRef s1)
#[rt::test]
async fn traversal_names_of_a_session() {
    traversal_names(Some("s1")).await;
}
/// a box listing with traversal names never writes outside the session dir (sessionRef null)
#[rt::test]
async fn traversal_names_of_any_session() {
    traversal_names(None).await;
}

/// host symlinks below the session dir are never followed (dirs, and appends to a linked file)
#[rt::test]
async fn host_symlinks_not_followed() {
    let f = fixture();
    let (host_dir, box_dir) = (f.host_dir(), f.dir());
    let outside = join(&[&f.base, "outside"]);
    let victim = join(&[&outside, "victim.jsonl"]);
    put(&victim, &line(1));
    mkdir(&host_dir);
    fs::symlink(&outside, &join(&[&host_dir, "s1"])).unwrap();
    fs::symlink(&victim, &join(&[&host_dir, "s1.jsonl"])).unwrap();
    put(&f.local(&[&box_dir, "s1.jsonl"]), &lines(&[1, 2]));
    put(&f.local(&[&box_dir, "s1", "subagents", "agent-a.jsonl"]), &line(3));
    f.pull(&f.claude(Some("s1"))).await;
    assert_eq!(read(&victim), line(1), "the link target is untouched");
    assert_eq!(fs::readdir(&outside).unwrap(), ["victim.jsonl"], "nothing written through the linked dir");
    assert!(!f.warnings.0.borrow().is_empty(), "the refusals are logged");
}

/// a session id that is not a plain name is refused
#[rt::test]
async fn session_id_must_be_plain() {
    let f = fixture();
    for session_ref in ["..", "../x", "a/b", "", "a\\b", "."] {
        let error = f.sync.pull_after_turn("b1", &f.claude(Some(session_ref)), signal()).await.unwrap_err();
        assert!(error.to_string().contains("session id"), "{session_ref:?}: {error}");
        let grok = f.request(BoxSyncAgent::Grok, &f.home, Some(session_ref));
        let error = f.sync.push_for_resume("b1", &grok, signal()).await.unwrap_err();
        assert!(error.to_string().contains("session id"), "{session_ref:?}: {error}");
    }
}

/// transcripts never land inside the daemon's deny roots
#[rt::test]
async fn deny_roots_hold() {
    let f = fixture();
    let hub = fake_box_hub([f.connection.clone() as Rc<dyn BoxConnection>]);
    let mut options = BoxTranscriptSyncOptions::new(join(&[&f.base, "app"]), hub);
    options.deny_roots = Some(vec![f.shared.clone()]);
    let sync = BoxTranscriptSyncService::new(options);
    put(&f.local(&[&f.dir(), "s1.jsonl"]), &line(1));
    sync.pull_after_turn("b1", &f.claude(Some("s1")), signal()).await.unwrap();
    assert!(!exists(&join(&[&f.host_dir(), "s1.jsonl"])));
}

/// box agent temp files (.orq-tmp) never mirror
#[rt::test]
async fn box_temp_files_skipped() {
    let f = fixture();
    let box_dir = f.dir();
    put(&f.local(&[&box_dir, "s1", "tool-results", ".r1.txt.orq-tmp-123"]), "partial");
    put(&f.local(&[&box_dir, "s1", "tool-results", "r1.txt"]), "done");
    f.pull(&f.claude(Some("s1"))).await;
    assert_eq!(fs::readdir(&join(&[&f.host_dir(), "s1", "tool-results"])).unwrap(), ["r1.txt"]);
}

/// a resume never overwrites a box transcript that is ahead of the host; the tail comes back instead
#[rt::test]
async fn resume_keeps_box_ahead() {
    let f = fixture();
    let host_file = join(&[&f.host_dir(), "s1.jsonl"]);
    let box_file = f.local(&[&f.dir(), "s1.jsonl"]);
    let request = f.claude(Some("s1"));
    put(&host_file, &line(1));
    f.push(&request).await;
    assert_eq!(read(&box_file), line(1));
    // A turn went on in the box but its pull never happened (the host died): the box is ahead.
    put(&box_file, &lines(&[1, 2, 3]));
    f.reads.borrow_mut().clear();
    f.push(&request).await;
    assert_eq!(read(&box_file), lines(&[1, 2, 3]), "the box copy is kept");
    assert_eq!(read(&host_file), lines(&[1, 2, 3]), "and its tail mirrored to the host");
    assert_eq!(f.first_read(|path| path.ends_with("s1.jsonl")).offset, size(&[1]), "only the tail moved");

    // The host is ahead (the chat went on elsewhere): pushed.
    put(&host_file, &lines(&[1, 2, 3, 4]));
    f.push(&request).await;
    assert_eq!(read(&box_file), lines(&[1, 2, 3, 4]));

    // Diverged (the box rewrote history after its last sync): the box copy stays, with a warning.
    let rewritten = lines(&[7, 8, 9, 10, 11]);
    put(&box_file, &rewritten);
    f.push(&request).await;
    assert_eq!(read(&box_file), rewritten);
    assert_eq!(read(&host_file), lines(&[1, 2, 3, 4]), "nor is the host copy overwritten");
    assert!(f.warned("diverged"), "{:?}", f.warnings.0);
}

/// a whole-file transcript the box changed since its last sync is kept; one it did not change is replaced
#[rt::test]
async fn resume_keeps_changed_whole_file() {
    let f = fixture();
    let (grok_home, dir) = grok_paths(&f);
    let host_file = join(&[&dir, "summary.json"]);
    let box_file = f.connection.local(&host_file);
    let request = f.request(BoxSyncAgent::Grok, &grok_home, Some("g-1"));
    put(&host_file, r#"{"generated_title":"A"}"#);
    f.push(&request).await;
    // The host's copy moved on, the box's did not: pushed.
    put(&host_file, r#"{"generated_title":"B!"}"#);
    f.push(&request).await;
    assert_eq!(read(&box_file), r#"{"generated_title":"B!"}"#);
    // The box's copy moved on since: kept.
    put(&box_file, r#"{"generated_title":"from the box"}"#);
    f.push(&request).await;
    assert_eq!(read(&box_file), r#"{"generated_title":"from the box"}"#);
}

/// a host copy changed behind the mirror cache is mirrored again; overlapping pulls of one file stay consistent
#[rt::test]
async fn host_copy_changed_behind_cache() {
    let f = fixture();
    let host_file = join(&[&f.host_dir(), "s1.jsonl"]);
    let box_file = f.local(&[&f.dir(), "s1.jsonl"]);
    let request = f.claude(Some("s1"));
    put(&box_file, &lines(&[1, 2]));
    f.pull(&request).await;
    // Something cut the host copy short; the box file did not change.
    put(&host_file, &line(1));
    f.pull(&request).await;
    assert_eq!(read(&host_file), lines(&[1, 2]), "the cache does not hide a short host copy");

    put(&box_file, &lines(&[1, 2, 3]));
    let pulls = (0..3).map(|_| {
        let (sync, request) = (f.sync.clone(), request.clone());
        rt::spawn(async move { sync.pull_after_turn("b1", &request, signal()).await })
    });
    rt::promise::all(pulls.collect::<Vec<_>>()).await.unwrap();
    assert_eq!(read(&host_file), lines(&[1, 2, 3]));
}
