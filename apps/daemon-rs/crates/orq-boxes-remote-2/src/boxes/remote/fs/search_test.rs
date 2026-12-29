//! Port of apps/daemon/src/boxes/remote/fs/search.test.ts
//!
//! Cancellation of the box-side listers and searches: the request's signal kills the process IN the box.
use crate::boxes::remote::fs::test_box::{BoxDiskConnection, BoxDiskOptions, box_disk_connection};
use orq_api_5::api_pkg::FsSearchTool;
use orq_boxes_1::boxes::contracts::{BoxExecOptions, BoxProcess, BoxProcessExt};
use orq_boxes_remote_1::boxes::remote::fs::exec::box_tools;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::BoxProjectFs;
use orq_boxes_remote_1::boxes::remote::fs::search::{BoxSearchOptions, list_box_project_files, search_box_project_files};
use orq_root_2::archive::on_path;
use orq_root_2::search::{FsSearchError, ListProjectFilesOptions};
use rt::abort::AbortController;
use rt::fs::MkdirOptions;
use rt::fs::sync;
use rt::process::SIGHUP;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, Error};
use std::cell::RefCell;
use std::rc::Rc;

const PROJECT: &str = "/ws/acme/engine";

fn setup(files: usize) -> (TempDir, BoxProjectFs, Rc<BoxDiskConnection>) {
    let dir = temp_dir("orq-box-search-");
    let connection = box_disk_connection(BoxDiskOptions { disk: sync::realpath(dir.path()).unwrap(), ..Default::default() });
    let root = connection.local(PROJECT);
    sync::mkdir(&root, MkdirOptions::RECURSIVE).unwrap();
    for i in 0..files {
        sync::mkdir(&format!("{root}/dir{i}"), MkdirOptions::RECURSIVE).unwrap();
        sync::write_file(&format!("{root}/dir{i}/file.txt"), format!("needle {i}\n").repeat(200)).unwrap();
    }
    (dir, BoxProjectFs::new(connection.clone()), connection)
}

/// Aborts `controller` the moment `command` starts in the box; the processes it saw. A `sleep` runs in its place: the real one may
/// end by itself before the abort reaches it.
fn abort_on_spawn(connection: &BoxDiskConnection, command: &'static str, controller: &AbortController) -> Rc<RefCell<Vec<Rc<dyn BoxProcess>>>> {
    let started: Rc<RefCell<Vec<Rc<dyn BoxProcess>>>> = Rc::default();
    let (seen, below, controller) = (started.clone(), connection.exec.borrow().clone(), controller.clone());
    connection.exec.replace(Rc::new(move |options| {
        let ours = options.command == command;
        let options = if ours { BoxExecOptions { command: "sleep".into(), args: vec!["600".into()], ..options } } else { options };
        let process = below(options)?;
        if ours {
            seen.borrow_mut().push(process.clone());
            // Once the caller has wired its abort listener (right after the spawn returns).
            let controller = controller.clone();
            rt::spawn(async move {
                rt::promise::tick().await;
                controller.abort();
            })
            .detach();
        }
        Ok(process)
    }));
    started
}

async fn killed(process: &Rc<dyn BoxProcess>) {
    if process.exit_code().is_none() && process.signal_code().is_none() {
        let exited = Deferred::new();
        let done = exited.clone();
        process.once_exit(move |_, _| _ = done.resolve(()));
        exited.promise().await;
    }
    assert!(process.killed() || process.signal_code().is_some(), "the box process was killed");
}
fn cancelled(error: &Error) -> (i64, String) {
    let error = error.downcast_ref::<FsSearchError>().unwrap();
    (error.status, error.code.clone())
}

/// "a cancelled search kills ripgrep in the box and answers 499"
#[rt::test]
async fn a_cancelled_search_kills_ripgrep_in_the_box() {
    if !on_path("rg") {
        return;
    }
    let (_dir, fs, connection) = setup(50);
    let controller = AbortController::new();
    let started = abort_on_spawn(&connection, "rg", &controller);
    let options = BoxSearchOptions { query: "needle".into(), signal: Some(controller.signal()), ..Default::default() };
    let error = search_box_project_files(&fs, PROJECT, options).await.unwrap_err();
    assert_eq!(cancelled(&error), (499, "REQUEST_ABORTED".into()));
    let started = started.borrow().clone();
    assert_eq!(started.len(), 1);
    killed(&started[0]).await;
}

/// "a cancelled quick-open listing kills its lister in the box"
#[rt::test]
async fn a_cancelled_quick_open_listing_kills_its_lister() {
    if !on_path("rg") {
        return;
    }
    let (_dir, fs, connection) = setup(50);
    let controller = AbortController::new();
    let started = abort_on_spawn(&connection, "rg", &controller);
    let options = ListProjectFilesOptions { signal: Some(controller.signal()), ..Default::default() };
    let error = list_box_project_files(&fs, PROJECT, options).await.unwrap_err();
    assert_eq!(cancelled(&error).0, 499);
    let started = started.borrow().clone();
    killed(&started[0]).await;
}

/// "an already-cancelled search starts nothing in the box"
#[rt::test]
async fn an_already_cancelled_search_starts_nothing() {
    let (_dir, fs, connection) = setup(0);
    let controller = AbortController::new();
    controller.abort();
    let options = BoxSearchOptions { query: "needle".into(), signal: Some(controller.signal()), ..Default::default() };
    assert!(search_box_project_files(&fs, PROJECT, options).await.unwrap_err().is::<FsSearchError>());
    assert!(connection.execs.borrow().is_empty());
}

/// "the max-results cap stops ripgrep early and reports the limit"
#[rt::test]
async fn the_max_results_cap_stops_ripgrep_early() {
    if !on_path("rg") {
        return;
    }
    let (_dir, fs, _connection) = setup(1);
    let options = BoxSearchOptions { query: "needle".into(), max_results: Some(5.into()), ..Default::default() };
    let result = search_box_project_files(&fs, PROJECT, options).await.unwrap();
    assert_eq!((result.total_matches, result.limit_hit, result.tool), (5, true, FsSearchTool::Rg));
}

/// "a tool probe cut off by a dropped link is reported and asked again, not taken for a box without tools"
#[rt::test]
async fn a_tool_probe_cut_off_by_a_dropped_link_is_reported_and_asked_again() {
    let (_dir, fs, connection) = setup(0);
    let exec = connection.exec.borrow().clone();
    let (below, dropped) = (exec.clone(), Rc::downgrade(&connection));
    connection.exec.replace(Rc::new(move |options| {
        let process = below(BoxExecOptions { command: "sleep".into(), args: vec!["600".into()], ..options })?;
        let (dropped, killed) = (dropped.clone(), process.clone());
        rt::spawn(async move {
            rt::promise::tick().await;
            dropped.upgrade().unwrap().set_connected(false);
            killed.kill(Some(SIGHUP));
        })
        .detach();
        Ok(process)
    }));
    assert_eq!(box_tools(&fs).await.unwrap_err().code(), Some("BOX_NOT_READY"));
    connection.exec.replace(exec);
    connection.set_connected(true);
    let (_other_dir, other, _other_connection) = setup(0);
    assert_eq!(box_tools(&fs).await.unwrap(), box_tools(&other).await.unwrap());
}
