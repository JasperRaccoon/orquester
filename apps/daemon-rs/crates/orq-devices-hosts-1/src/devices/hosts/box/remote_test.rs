//! Port of apps/daemon/src/devices/hosts/box/remote.test.ts.
use super::*;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};
use rt::abort::AbortController;
use rt::process::{SpawnSyncOptions, exec_file_sync, node_path};
use rt::testing::temp_dir;

fn sh(command: &str, args: &[&str]) -> BoxExecOptions {
    BoxExecOptions { command: command.into(), args: args.iter().map(|arg| (*arg).to_owned()).collect(), ..Default::default() }
}
fn env(pairs: &[(&str, &str)]) -> Env {
    pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// box device host remote commands: lays out Blacksmith boxes under the cache paths and own machines under ~/.orquester
#[test]
fn lays_out_boxes() {
    let blacksmith = remote_layout("blacksmith", "/Users/runner");
    assert_eq!(blacksmith.tools, "/var/lib/orquester/devices/tools");
    assert_eq!(blacksmith.hub_entry, "/var/lib/orquester/devices/tools/node_modules/expo-device-hub/dist/server/cli.mjs");
    assert_eq!(blacksmith.agent_device_entry, "/var/lib/orquester/devices/tools/node_modules/agent-device/bin/agent-device.mjs");
    assert_eq!(remote_layout("byo", "/Users/me").agent_state, "/Users/me/.orquester/devices/agent-device");
}

/// box device host remote commands: parses the probe
#[test]
fn parses_the_probe() {
    let probe = parse_probe(concat!(
        "path=/opt/homebrew/bin:/usr/bin\nos=Darwin\nnode=/usr/local/bin/node\nnode_version=v22.11.0\nnpm=/usr/local/bin/npm\nvm=1\n",
        "xcode=Xcode 26.6 Build version 17E202 \nsimctl=1\n",
        "xcode_path=/Library/Developer/CommandLineTools\ndevtools=0\ncpus=14\nmem_free_bytes=17179869184\ndisk_free_kb=1048576\n"
    ));
    let expected = RemoteProbe {
        path: "/opt/homebrew/bin:/usr/bin".into(),
        os: "Darwin".into(),
        node_path: Some("/usr/local/bin/node".into()),
        node_major: Some(22),
        node_version: Some("v22.11.0".into()),
        npm_path: Some("/usr/local/bin/npm".into()),
        vm: Some(true),
        xcode: Some("Xcode 26.6 Build version 17E202".into()),
        simctl: true,
        kvm: None,
        xcode_path: Some("/Library/Developer/CommandLineTools".into()),
        dev_tools: Some(false),
        cpus: Some(14),
        mem_free_bytes: Some(17_179_869_184),
        disk_free_bytes: Some(1024 * 1024 * 1024),
    };
    assert_eq!(probe, expected);
    assert_eq!(parse_probe("os=Linux\nnode=\nkvm=0\n").node_major, None);
    assert_eq!(remote_env(&probe), env(&[("PATH", "/usr/local/bin:/opt/homebrew/bin:/usr/bin"), ("FORCE_COLOR", "0"), ("NO_COLOR", "1")]));
}

/// box device host remote commands: runs the probe through a box connection
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "this machine plays a Linux box")]
async fn runs_the_probe_through_a_box_connection() {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let options = ExecRemoteOptions { timeout_ms: Some(30_000), ..Default::default() };
    let result = exec_remote(&*connection, sh("/bin/sh", &["-c", PROBE_SCRIPT]), options).await.unwrap();
    assert_eq!(result.exit_code, 0);
    let probe = parse_probe(&result.stdout);
    assert_eq!(probe.os, "Linux");
    assert!(probe.node_major.is_some_and(|major| major >= 22));
}

/// box device host remote commands: execRemote collects output, reports exit codes and times out
#[rt::test]
async fn exec_remote_collects_output_and_times_out() {
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let original = connection.exec.borrow().clone();
    let exits: Rc<RefCell<Vec<Promise<Option<String>>>>> = Rc::default();
    let seen = exits.clone();
    connection.exec.replace(Rc::new(move |options| {
        let process = original(options)?;
        let exited = Deferred::new();
        seen.borrow_mut().push(exited.promise());
        process.once_exit(move |_, signal| {
            exited.resolve(signal.map(str::to_owned));
        });
        Ok(process)
    }));
    let last_exit = || exits.borrow().last().cloned().unwrap();
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let sink = lines.clone();
    let on_line: Rc<dyn Fn(&str)> = Rc::new(move |line| sink.borrow_mut().push(line.to_owned()));
    let command = sh("/bin/sh", &["-c", r#"printf "a\nb\n"; echo err >&2; exit 3"#]);
    let ok = exec_remote(&*connection, command, ExecRemoteOptions { on_line: Some(on_line), ..Default::default() }).await.unwrap();
    assert_eq!((ok.exit_code, ok.stdout.as_str(), ok.stderr.trim()), (3, "a\nb\n", "err"));
    lines.borrow_mut().sort();
    assert_eq!(*lines.borrow(), ["a", "b", "err"]);
    // TS mocks `setTimeout` for this one command: a real 50 ms deadline here, since the child must really die.
    let timed = exec_remote(&*connection, sh("sleep", &["5"]), ExecRemoteOptions { timeout_ms: Some(50), ..Default::default() });
    let error = timed.await.unwrap_err();
    assert_eq!(error.message(), "sleep 5 timed out after 0 s");
    assert_ne!(last_exit().await, None, "the timed-out child was terminated");
    let abort = AbortController::new();
    let pending = exec_remote(&*connection, sh("sleep", &["5"]), ExecRemoteOptions { signal: Some(abort.signal()), ..Default::default() });
    let reason = Error::new("caller-cancelled");
    abort.abort_with(reason.clone());
    assert!(pending.await.unwrap_err().same(&reason));
    assert_ne!(last_exit().await, None, "the cancelled child was terminated");
}

/// box device host remote commands: starts the hub detached, token-gated on a random loopback port, with stdout dropped
#[rt::test]
async fn starts_the_hub_with_stdout_dropped() {
    let dir = temp_dir("orq-hub-command-");
    let entry = dir.write("hub.mjs", r#"console.log("startup-token-SECRET"); console.error(JSON.stringify(process.argv.slice(2)));"#);
    let layout = RemoteLayout { root: dir.path().to_owned(), hub_entry: entry, ..remote_layout("blacksmith", "/Users/runner") };
    let input =
        HubCommandInput { node_path: &node_path(), layout: &layout, platform: DevicePlatform::Ios, stream_flags: IOS_VM_STREAM_FLAGS, env: &Env::new() };
    let command = hub_command(&input);
    let connection = local_box_connection(LocalBoxConnectionOptions::default());
    let result = exec_remote(&*connection, command.clone(), ExecRemoteOptions::default()).await.unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "", "the hub's token-bearing startup URL is discarded");
    let args: Vec<String> = json::parse_as(result.stderr.trim()).unwrap();
    let after = |flag: &str| args[args.iter().position(|arg| arg == flag).unwrap() + 1].as_str();
    assert_eq!(after("--host"), "127.0.0.1");
    assert_eq!(after("--port"), "0");
    assert!(args.iter().any(|arg| arg == "--require-token"));
    assert_eq!(command.env.unwrap()["EXPO_DEVICE_HUB_STATE_DIR"], "/var/lib/orquester/devices/hub");
    assert!(command.env_unset.unwrap().iter().any(|key| key == "EXPO_DEVICE_HUB_SESSION_TOKEN"));
}

/// box device host remote commands: reads the hub state and the agent-device daemon's answer
#[test]
fn reads_the_hub_state_and_the_agent_device_answer() {
    let hub = |token: Option<&str>| Some(HubState { pid: 12, port: 3401, token: token.map(str::to_owned) });
    assert_eq!(parse_hub_state(r#"{"pid":12,"port":3401,"url":"x","token":"t"}"#), hub(Some("t")));
    assert_eq!(parse_hub_state(r#"{"pid":12,"port":3401}"#), hub(None));
    assert_eq!(parse_hub_state("{"), None);
    let answer = parse_agent_device_start("noise\n{\"httpPort\":4100,\"token\":\"abc\"}\n");
    assert_eq!(answer, Some(AgentDeviceStart { http_port: 4100, token: "abc".into() }));
    assert_eq!(parse_agent_device_start(r#"{"httpPort":4100,"token":""}"#), None);
    let expected = env(&[
        ("PATH", "/p"),
        ("AGENT_DEVICE_STATE_DIR", "/var/lib/orquester/devices/agent-device"),
        ("AGENT_DEVICE_DAEMON_SERVER_MODE", "http"),
        ("AGENT_DEVICE_DAEMON_IDLE_TIMEOUT_MS", "0"),
        ("AGENT_DEVICE_NO_UPDATE_NOTIFIER", "1"),
    ]);
    assert_eq!(agent_device_env(&remote_layout("blacksmith", "/h"), &env(&[("PATH", "/p")])), expected);
}

// Uploaded archives: crafted zips and tarballs, listed by the real bsdtar when it is installed.

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    File,
    Dir,
    /// The data is the target.
    Symlink,
    /// Tar only; the data is the target.
    Hardlink,
}
type CraftedEntry = (&'static str, Kind, &'static str);

/// A stored (uncompressed) zip with Unix modes, so a symlink entry is a symlink.
fn craft_zip(entries: &[CraftedEntry]) -> Vec<u8> {
    let (mut locals, mut directory) = (Vec::<u8>::new(), Vec::<u8>::new());
    fn put(out: &mut Vec<u8>, fields: &[(u32, usize)]) {
        for (value, bytes) in fields {
            out.extend_from_slice(&value.to_le_bytes()[..*bytes]);
        }
    }
    for (name, kind, data) in entries {
        let data = if *kind == Kind::Dir { "" } else { data };
        let mode: u32 = match kind {
            Kind::Dir => 0o40755,
            Kind::Symlink => 0o120777,
            _ => 0o100644,
        };
        let (crc, size, name_length, offset) = (rt::zlib::crc32(data.as_bytes()), data.len() as u32, name.len() as u32, locals.len() as u32);
        put(&mut locals, &[(0x0403_4b50, 4), (20, 2), (0, 4), (0, 4), (crc, 4), (size, 4), (size, 4), (name_length, 2), (0, 2)]);
        locals.extend_from_slice(name.as_bytes());
        locals.extend_from_slice(data.as_bytes());
        put(&mut directory, &[(0x0201_4b50, 4), ((3 << 8) | 20, 2), (20, 2), (0, 4), (0, 4), (crc, 4), (size, 4), (size, 4), (name_length, 2)]);
        put(&mut directory, &[(0, 4), (0, 4), (mode << 16, 4), (offset, 4)]);
        directory.extend_from_slice(name.as_bytes());
    }
    let (count, start, size) = (entries.len() as u32, locals.len() as u32, directory.len() as u32);
    locals.extend(directory);
    put(&mut locals, &[(0x0605_4b50, 4), (0, 4), (count, 2), (count, 2), (size, 4), (start, 4), (0, 2)]);
    locals
}

/// A ustar tarball.
fn craft_tar(entries: &[CraftedEntry]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, kind, value) in entries {
        let mut header = [0u8; 512];
        let mut put = |at: usize, text: &str| header[at..at + text.len()].copy_from_slice(text.as_bytes());
        let data = if *kind == Kind::File { value.as_bytes() } else { b"" };
        put(0, name);
        put(100, if *kind == Kind::Dir { "0000755\0" } else { "0000644\0" });
        put(108, "0000000\0");
        put(116, "0000000\0");
        put(124, &format!("{:011o}\0", data.len()));
        put(136, "00000000000\0");
        put(156, ["0", "5", "2", "1"][*kind as usize]);
        if matches!(kind, Kind::Symlink | Kind::Hardlink) {
            put(157, value);
        }
        put(257, "ustar\0");
        put(263, "00");
        put(148, "        ");
        let sum: u32 = header.iter().map(|byte| u32::from(*byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(512), 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

fn bsdtar(args: &[&str]) -> rt::Result<String> {
    exec_file_sync("bsdtar", args, SpawnSyncOptions::default())
}

/// What the box would answer: `bsdtar -tf` and `-tvf` of the archive.
fn listed(bytes: &[u8], file: &str) -> (String, String) {
    let dir = temp_dir("orq-archive-");
    let path = dir.write(file, bytes);
    (bsdtar(&["-tf", &path]).unwrap(), bsdtar(&["-tvf", &path]).unwrap())
}

const APP: [CraftedEntry; 3] = [("Payload/", Kind::Dir, ""), ("Payload/Demo.app/", Kind::Dir, ""), ("Payload/Demo.app/Info.plist", Kind::File, "x")];

/// uploaded archives (bsdtar listings): a crafted zip, ipa or tarball: only entries that stay inside pass
#[test]
fn only_entries_that_stay_inside_pass() {
    use Kind::{File, Hardlink, Symlink};
    if bsdtar(&["--version"]).is_err() {
        eprintln!("skipped: bsdtar is not installed");
        return;
    }
    let link = Some(r"link .* points outside");
    let cases: [(&[CraftedEntry], Option<&str>); 13] = [
        (&[], None),
        (&[("Payload/Demo.app/Current", Symlink, "Info.plist"), ("Payload/Demo.app/up", Symlink, "../Demo.app/Info.plist")], None),
        (&[("../escape.txt", File, "x")], Some("points outside")),
        (&[("Payload/../../escape.txt", File, "x")], Some("points outside")),
        (&[("/etc/evil", File, "x")], Some("points outside")),
        (&[("Payload/Demo.app/ssh", Symlink, "/Users/runner/.ssh")], link),
        (&[("Payload/Demo.app/up", Symlink, "../../../Library")], link),
        (&[("Payload/a b -> c.txt", File, "x")], None),
        (&[("Payload/hard", Hardlink, "Payload/Demo.app/Info.plist")], None),
        (&[("Payload/hard", Hardlink, "../outside")], link),
        // `x/y/l` leads to the root, so the file system takes `x/y/l/../..` two levels above it.
        (&[("x/y/l", Symlink, "../.."), ("m", Symlink, "x/y/l/../..")], Some(r#"link "m" points outside"#)),
        (&[("x/y/l", Symlink, "../.."), ("x/y/L/m", Symlink, "../..")], Some(r#"entry "x/y/L/m" is inside a link"#)),
        (&[("x/y/l", Symlink, "../.."), ("h", Hardlink, "x/y/l")], Some(r#"link "h" points outside"#)),
    ];
    for (more, problem) in cases {
        let entries = [&APP, more].concat();
        let mut archives = vec![("x.tar", craft_tar(&entries))];
        if entries.iter().all(|(_, kind, _)| *kind != Hardlink) {
            archives.push(("x.ipa", craft_zip(&entries)));
        }
        for (file, bytes) in archives {
            let (names, verbose) = listed(&bytes, file);
            let found = archive_listing_problem(&names, &verbose);
            match problem {
                None => assert_eq!(found, None, "{file}: {names}"),
                Some(problem) => {
                    let found = found.unwrap_or_default();
                    assert!(rt::Regex::new(problem, "").unwrap().test(&found), "{file}: {names}: {found}");
                }
            }
        }
    }
}

/// uploaded archives (bsdtar listings): listings that disagree, special files, unreadable names and empty archives are refused
#[test]
fn odd_listings_are_refused() {
    let refused = |names: &str, verbose: &str, why: &str| {
        let found = archive_listing_problem(names, verbose).unwrap_or_default();
        assert!(found.contains(why), "{found}");
    };
    refused("", "", "empty");
    refused("a\nb\n", "-rw-r--r--  0 u g 1 Oct 27 07:32 a\n", "cannot be read");
    refused("dev\n", "crw-r--r--  0 u g 0 Oct 27 07:32 dev\n", "not a file, directory or link");
    refused("a\tb\n", "-rw-r--r--  0 u g 1 Oct 27 07:32 a\tb\n", "unreadable name");
    refused("l\n", "lrwxr-xr-x  0 u g 0 Oct 27 07:32 l\n", "cannot be read");
}
