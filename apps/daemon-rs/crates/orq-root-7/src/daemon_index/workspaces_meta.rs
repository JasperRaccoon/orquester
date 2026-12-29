//! The workspaces and projects on disk, and their metadata side-table (workspaces.json).
use orq_api_5::api_pkg::{ProjectSummary, WorkspaceSummary};
use super::config_files::{run_after, write_json_file};
use orq_config_3::config_pkg::{WorkspacesConfig, create_default_workspaces_config, parse_workspaces_config};
use orq_root_5::repo_id::{detect_repo_info, remote_repo_fields};
use rt::path::join;
use rt::{Error, Promise, Result, console, fs, intl, json, promise, sort};
use std::cell::RefCell;

/// Resolve `target` and verify it is `root` itself or strictly inside it (after following symlinks). The realpath when safe, else `None`:
/// the destructive delete endpoints reject path traversal and symlink escapes with it.
pub(super) async fn resolve_within_workspaces(target: &str, root: &str) -> Option<String> {
    // An error: the target (or root) doesn't exist.
    let real_target = fs::realpath(target).await.ok()?;
    let real_root = fs::realpath(root).await.ok()?;
    if real_target == real_root || real_target.starts_with(&format!("{real_root}/")) {
        return Some(real_target);
    }
    None
}

/// Whether `path` itself is a symlink; false when there is nothing there.
pub(super) async fn is_symlink(path: &str) -> bool {
    fs::lstat(path).await.is_ok_and(|entry| entry.is_symbolic_link())
}

/// The visible directories of `path`, sorted; none when it is missing.
pub(super) async fn list_directories(path: &str) -> Result<Vec<String>> {
    let entries = match fs::readdir_types(path).await {
        Ok(entries) => entries,
        Err(error) if error.code() == Some("ENOENT") => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names: Vec<String> =
        entries.into_iter().filter(|entry| entry.is_directory() && !entry.name.starts_with('.')).map(|entry| entry.name).collect();
    sort::sort_by(&mut names, |a, b| intl::locale_compare(a, b));
    Ok(names)
}

pub(super) async fn list_workspaces(workspaces_dir: &str, meta_file: &str) -> Result<Vec<WorkspaceSummary>> {
    let names = list_directories(workspaces_dir).await?;
    let meta = read_workspaces_meta(meta_file).await;
    promise::all(names.into_iter().map(|name| {
        let path = join(&[workspaces_dir, &name]);
        // The last of two entries with one name wins.
        let entry = meta.workspaces.iter().rfind(|w| w.name == name).cloned();
        async move {
            let projects = list_directories(&path).await?;
            // Counted against the directory listing, so names left over in `archivedProjects` for since-deleted dirs never inflate it.
            let archived = entry.as_ref().map(|entry| entry.archived_projects.as_slice()).unwrap_or_default();
            Ok(WorkspaceSummary {
                path,
                project_count: projects.len() as i64,
                archived_project_count: Some(projects.iter().filter(|project| archived.contains(project)).count() as i64),
                git_account_id: Some(entry.as_ref().and_then(|entry| entry.git_account_id.clone())),
                created_at: entry.as_ref().map(|entry| entry.created_at.clone()),
                is_archived: Some(entry.as_ref().is_some_and(|entry| entry.is_archived)),
                name,
                ..WorkspaceSummary::default()
            })
        }
    }))
    .await
}

pub(super) async fn list_projects(workspaces_dir: &str, workspace: &str, meta_file: &str) -> Result<Vec<ProjectSummary>> {
    let names = list_directories(&join(&[workspaces_dir, workspace])).await?;
    let meta = read_workspaces_meta(meta_file).await;
    let archived = meta.workspaces.into_iter().find(|w| w.name == workspace).map(|w| w.archived_projects).unwrap_or_default();
    promise::all(names.into_iter().map(|name| {
        let path = join(&[workspaces_dir, workspace, &name]);
        let workspace = workspace.to_owned();
        let is_archived = Some(archived.contains(&name));
        async move {
            let repo = detect_repo_info(&path).await;
            // repoKey, repoName and cloneUrl come together off a parseable origin, credentials stripped.
            let remote = repo.as_ref().and_then(|repo| json::non_empty(repo.origin_url.as_deref())).and_then(remote_repo_fields);
            let (repo_key, repo_name, clone_url) = match remote {
                Some(remote) => (Some(remote.repo_key), Some(remote.repo_name), Some(remote.clone_url)),
                None => (None, None, None),
            };
            Ok(ProjectSummary {
                name,
                workspace,
                path,
                is_archived,
                repo_id: repo.map(|repo| repo.repo_id),
                repo_key,
                repo_name,
                clone_url,
                ..ProjectSummary::default()
            })
        }
    }))
    .await
}

/// Tolerant read for the read-only paths: a missing or unreadable file is an empty side-table. Never the basis of a write
/// (see [`mutate_workspaces_meta`]).
pub(super) async fn read_workspaces_meta(file: &str) -> WorkspacesConfig {
    match read_parsed(file).await {
        Ok(config) => config,
        Err(_) => create_default_workspaces_config(),
    }
}

async fn read_parsed(file: &str) -> Result<WorkspacesConfig> {
    parse_workspaces_config(&json::parse(&fs::read_file_to_string(file).await?)?)
}

/// Read for the read-modify-write paths: no file yet is a fresh default, one that is there but unreadable fails and stays intact for hand
/// repair (a default written over it would drop every workspace's account, creation date and archive state).
///
/// The detail (absolute path, parse error) is only logged: a thrown message reaches the remote client in the 500 body.
async fn read_workspaces_meta_strict(file: &str) -> Result<WorkspacesConfig> {
    let refused = || Error::new("workspaces.json is unreadable; refusing to overwrite it.");
    let raw = match fs::read_file_to_string(file).await {
        Ok(raw) => raw,
        Err(error) if error.code() == Some("ENOENT") => return Ok(create_default_workspaces_config()),
        Err(error) => {
            console::error(&format!("Failed to read workspaces meta ({file}) {error:?}"));
            return Err(refused());
        }
    };
    json::parse(&raw).and_then(|value| parse_workspaces_config(&value)).map_err(|error| {
        console::error(&format!("Failed to parse workspaces meta ({file}) {error:?}"));
        refused()
    })
}

/// Run `mutate` against a freshly read workspaces.json and persist the result, all such mutations serialized on both transports. A corrupt
/// file fails instead of being replaced by an empty side-table, and a mutation that changed nothing writes nothing.
pub(super) async fn mutate_workspaces_meta<T: Clone + 'static>(file: &str, mutate: impl FnOnce(&mut WorkspacesConfig) -> T + 'static) -> Result<T> {
    thread_local!(static QUEUE: RefCell<Promise<()>> = RefCell::new(Promise::resolved(())));
    let file = file.to_owned();
    let run = run_after(&QUEUE, async move {
        let mut meta = read_workspaces_meta_strict(&file).await?;
        let before = json::stringify(&meta);
        let result = mutate(&mut meta);
        if json::stringify(&meta) != before {
            write_json_file(&file, &json::to_value(&meta)).await?;
        }
        Ok(result)
    });
    run.await
}

/// Drop a project name from its workspace's archived ones, on delete and on (re)create: a directory that takes a name left over in the
/// archive list must never come back invisible.
pub(super) async fn prune_archived_project(meta_file: &str, workspace: &str, project: &str) -> Result<()> {
    let (workspace, project) = (workspace.to_owned(), project.to_owned());
    mutate_workspaces_meta(meta_file, move |meta| {
        if let Some(entry) = meta.workspaces.iter_mut().find(|w| w.name == workspace) {
            entry.archived_projects.retain(|name| *name != project);
        }
    })
    .await
}
