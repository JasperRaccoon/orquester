//! node-pty's behaviour, against tests/golden/cases.json (recorded from the real one) and the live terminals below.
use pty::{IExitEvent, IPty, IPtyForkOptions};
use rt_core::runtime::run_test;
use rt_core::{Deferred, env};
use serde_json::{Value as Json, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Mutex;

/// Held while a terminal opens: its master is marked close-on-exec a step after it exists on macOS, and the tests share one process.
static OPENING: Mutex<()> = Mutex::new(());

fn spawn(file: &str, args: &[String], options: IPtyForkOptions) -> rt_core::Result<IPty> {
    let _opening = OPENING.lock().unwrap();
    pty::spawn(file, args, options)
}

/// Collects a terminal's text, calls `on_output` with all of it so far after each piece, and resolves with its exit.
async fn finish(term: &IPty, on_output: impl Fn(&str) + 'static) -> (String, IExitEvent) {
    let text = Rc::new(RefCell::new(String::new()));
    let so_far = text.clone();
    term.on_data(move |piece| {
        so_far.borrow_mut().push_str(piece);
        on_output(&so_far.borrow());
    });
    let exit = Deferred::new();
    let done = exit.clone();
    term.on_exit(move |e| {
        done.resolve(*e);
    });
    let exit = exit.promise().await;
    (text.take(), exit)
}

fn sh(script: &str) -> IPty {
    spawn("sh", &["-c".into(), script.into()], IPtyForkOptions { cwd: Some("/tmp".into()), ..Default::default() }).unwrap()
}

fn options(o: &Json) -> IPtyForkOptions {
    let text = |key: &str| o[key].as_str().map(str::to_owned);
    IPtyForkOptions {
        name: text("name"),
        cols: o["cols"].as_i64(),
        rows: o["rows"].as_i64(),
        cwd: text("cwd"),
        env: o["env"].as_object().map(|e| e.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned())).collect()),
    }
}

/// Recorded on Linux: the other platforms word and lay out some of it differently.
#[cfg(target_os = "linux")]
#[test]
fn every_case_runs_as_under_node_pty() {
    let golden: serde_json::Map<String, Json> = serde_json::from_str(include_str!("golden/cases.json")).unwrap();
    assert!(golden.len() > 30);
    run_test(false, async move {
        for (title, recorded) in golden {
            let case = &recorded["case"];
            let args: Vec<String> = serde_json::from_value(case["args"].clone()).unwrap();
            let term = spawn(case["file"].as_str().unwrap(), &args, options(&case["options"])).unwrap();
            let steps = case["steps"].as_array().cloned().unwrap_or_default();
            let (next, typed) = (Cell::new(0), term.clone());
            let (output, exit) = finish(&term, move |all| {
                while let Some(step) = steps.get(next.get()).filter(|s| all.contains(s["after"].as_str().unwrap())) {
                    next.set(next.get() + 1);
                    if let Some(input) = step["write"].as_str() {
                        typed.write(input);
                    }
                    if let Some(size) = step["resize"].as_array() {
                        typed.resize(size[0].as_i64().unwrap(), size[1].as_i64().unwrap()).unwrap();
                    }
                    if step.get("kill").is_some() {
                        typed.kill(step["number"].as_i64().map(|n| n as i32));
                    }
                }
            })
            .await;
            let expected = json!([recorded["exitCode"], recorded["signal"]]);
            assert_eq!(json!([exit.exit_code, exit.signal]), expected, "{title}: {output:?}");
            if let Some(length) = recorded["length"].as_u64() {
                assert_eq!(output.len() as u64, length, "{title}");
            }
            if let Some(expected) = recorded["output"].as_str() {
                assert_eq!(output, expected, "{title}");
            }
        }
    });
}

#[test]
fn a_closed_terminal_ignores_input_and_kills_and_refuses_a_resize() {
    run_test(false, async {
        let term = sh("exit 2");
        assert_eq!(finish(&term, |_| {}).await.1, IExitEvent { exit_code: 2, signal: 0 });
        term.write("late");
        term.kill(None);
        term.kill(Some(libc::SIGKILL));
        assert_eq!(term.resize(10, 10).unwrap_err().message(), "ioctl(2) failed, EBADF");
    });
}

#[test]
fn a_size_must_be_positive() {
    run_test(false, async {
        let term = sh("sleep 30");
        for (cols, rows) in [(0, 5), (5, 0), (-1, 5)] {
            assert_eq!(term.resize(cols, rows).unwrap_err().message(), "resizing must be done using positive cols and rows");
        }
        term.resize(33, 44).unwrap();
        term.kill(None);
        assert_eq!(finish(&term, |_| {}).await.1.signal, libc::SIGHUP as i64);
    });
}

#[test]
fn a_listener_turned_off_hears_no_more() {
    run_test(false, async {
        let term = sh("echo x");
        let heard = Rc::new(Cell::new(0));
        let count = heard.clone();
        term.on_data(move |_| count.set(count.get() + 1)).off();
        let (output, _) = finish(&term, |_| {}).await;
        assert_eq!((output.as_str(), heard.get()), ("x\r\n", 0));
    });
}

#[test]
fn the_daemons_environment_is_the_default_without_its_multiplexer() {
    for name in ["TMUX", "TMUX_PANE", "STY", "WINDOW", "WINDOWID", "TERMCAP", "COLUMNS", "LINES", "KEPT"] {
        env::set(name, "x");
    }
    env::set("TERM", "from-the-daemon");
    run_test(false, async {
        let (output, _) = finish(&spawn("env", &[], IPtyForkOptions::default()).unwrap(), |_| {}).await;
        let lines: Vec<&str> = output.lines().collect();
        assert!(lines.contains(&"KEPT=x") && lines.contains(&"TERM=from-the-daemon"));
        assert!(!lines.iter().any(|l| ["TMUX", "STY=", "WINDOW", "TERMCAP", "COLUMNS", "LINES"].iter().any(|n| l.starts_with(n))), "{output}");
        // One given in the options is taken as it is.
        let given = IPtyForkOptions { env: Some(env::all()), ..Default::default() };
        let (output, _) = finish(&spawn("env", &[], given).unwrap(), |_| {}).await;
        assert!(output.lines().any(|l| l == "TMUX=x"));
    });
}

#[test]
fn a_stopped_clock_changes_nothing() {
    run_test(true, async {
        let (output, exit) = finish(&sh("sleep 0.3; echo late; exit 4"), |_| {}).await;
        assert_eq!((output.as_str(), exit.exit_code), ("late\r\n", 4));
    });
}

/// A daemon that starts processes must not hand them its terminals.
#[test]
fn the_master_does_not_leak_into_other_children() {
    run_test(false, async {
        let term = sh("sleep 30");
        let listing = {
            let _none_opening = OPENING.lock().unwrap();
            std::process::Command::new("sh").args(["-c", "ls -l /dev/fd/"]).output().unwrap()
        };
        let listing = String::from_utf8_lossy(&listing.stdout).into_owned();
        assert!(!listing.contains("ptmx"), "{listing}");
        term.kill(None);
        finish(&term, |_| {}).await;
    });
}

#[test]
fn a_listener_that_panics_does_not_end_the_terminal() {
    run_test(false, async {
        let term = sh("echo first; read line; echo $line");
        let (writes, first) = (term.clone(), Cell::new(true));
        term.on_data(move |_| {
            if first.replace(false) {
                writes.write("second\n");
                panic!("a listener");
            }
        });
        let ended = tokio::time::timeout(std::time::Duration::from_secs(60), finish(&term, |_| {})).await;
        let (output, exit) = ended.expect("the exit is told");
        assert!(output.contains("second"), "{output}");
        assert_eq!(exit.exit_code, 0);
    });
}
