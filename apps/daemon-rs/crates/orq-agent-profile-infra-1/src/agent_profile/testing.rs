//! Port of apps/daemon/src/agent-profile/testing.ts
//!
//! Test doubles for the agent profile service and routes: an in-memory [`ProfileAdapter`] whose every call is recorded and can be held open.
//! Used by tests only.
use super::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginSourceLocation, PortableItem, PortableMcpServer,
    ProfileAdapter, user_source,
};
use super::errors::profile_errors;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AgentProfileAgentId, HookView, McpTransport, PluginInstallDraft, ProfileConflictPolicy, ProfileCopyableKind, ProfileInstructionsInfo,
    ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind,
};
use rt::{Deferred, LocalBoxFuture, Promise, fs, os, path, str16};
use rt::process::{ExecFileOptions, exec_file};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

/// `git args…` in `cwd`, without the user's own config.
pub async fn git(cwd: &str, args: &[&str]) {
    let config = ["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"];
    let mut env = rt::env::all();
    env.insert("GIT_CONFIG_NOSYSTEM".into(), "1".into());
    env.insert("GIT_CONFIG_GLOBAL".into(), "/dev/null".into());
    let options = ExecFileOptions { cwd: Some(cwd.into()), env: Some(env), ..ExecFileOptions::default() };
    exec_file("git", &[&config[..], args].concat(), options).await.unwrap();
}

/// Every entry under `dir`, by name, a directory before what it holds: `/` ends a directory, ` ->` a symbolic link.
pub async fn tree(dir: &str) -> Vec<String> {
    async fn walk(dir: &str, prefix: &str, out: &mut Vec<String>) {
        let mut entries = fs::readdir_types(dir).await.unwrap();
        rt::sort::sort_by(&mut entries, |a, b| rt::intl::locale_compare(&a.name, &b.name));
        for entry in entries {
            let suffix = if entry.is_directory() { "/" } else if entry.is_symbolic_link() { " ->" } else { "" };
            out.push(format!("{prefix}{}{suffix}", entry.name));
            if entry.is_directory() {
                Box::pin(walk(&path::join(&[dir, &entry.name]), &format!("{prefix}{}/", entry.name), out)).await;
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out).await;
    out
}

/// An editable user item. TS's `patch` argument is a struct update: `ProfileItem { id, ..fake_item(kind, name) }`.
pub fn fake_item(kind: ProfileItemKind, name: &str) -> ProfileItem {
    ProfileItem {
        id: format!("{kind}:{name}"),
        kind,
        name: name.to_owned(),
        enabled: true,
        toggleable: true,
        editable: true,
        deletable: true,
        locked: false,
        source: user_source(),
        revision: format!("rev-{name}"),
        ..Default::default()
    }
}

fn draft_name(draft: &ProfileItemDraft) -> String {
    match draft {
        ProfileItemDraft::Mcp { mcp } => mcp.name.clone(),
        ProfileItemDraft::Skill { document } | ProfileItemDraft::Command { document } => document.name.clone(),
        ProfileItemDraft::Hook { hook } => format!("{}-hook", hook.event),
        ProfileItemDraft::Plugin { plugin: PluginInstallDraft::Marketplace { plugin, marketplace } } => format!("{plugin}@{marketplace}"),
        ProfileItemDraft::Plugin { plugin: PluginInstallDraft::Spec { spec } } => spec.clone(),
        ProfileItemDraft::Marketplace { marketplace } => marketplace.name.clone().unwrap_or_else(|| "market".to_owned()),
    }
}

/// `{ itemIds: [id], notes: [] }`.
fn changed(id: &str) -> AdapterMutationResult {
    AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() }
}

#[derive(Clone, Debug, Default)]
pub struct FakeProfileAdapterOptions {
    /// Default: `/fake/<agent>/config`.
    pub paths: Option<Vec<String>>,
}

/// What a TS test's `class Adapter extends FakeProfileAdapter` overrides or adds. A `None` method is the fake's own (or undefined).
#[derive(Clone, Default)]
pub struct FakeAdapterOverrides {
    /// Called with the id instead of the fake's `export_item`; `None` is `super.exportItem(id)`.
    pub export_item: Option<Rc<dyn Fn(&str) -> Option<LocalBoxFuture<'static, rt::Result<PortableItem>>>>>,
    pub plugin_source: Option<Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, rt::Result<PluginSourceLocation>>>>,
    pub keep_both_names: Option<Rc<dyn Fn(Vec<KeepBothRequest>, Option<KeepBothTaken>) -> LocalBoxFuture<'static, rt::Result<Vec<String>>>>>,
}

/// An adapter over an in-memory item list. `calls` records every call by its TS name (`"setEnabled"`, …), which is also what `hold` and
/// `fail_next` take: `hold(method)` makes the next call of that method wait until released; `fail_next(method, error)` makes it fail.
pub struct FakeProfileAdapter {
    pub agent: AgentProfileAgentId,
    pub items: RefCell<Vec<ProfileItem>>,
    pub instructions_text: RefCell<String>,
    pub calls: RefCell<Vec<String>>,
    pub closed: Cell<i64>,
    pub paths: RefCell<Vec<String>>,
    /// Portable items handed to `import_item`, in order.
    pub imported: RefCell<Vec<PortableItem>>,
    /// The temp skill dirs `export_item` created.
    pub exported_dirs: RefCell<Vec<String>>,
    pub overrides: RefCell<FakeAdapterOverrides>,
    holds: RefCell<IndexMap<String, VecDeque<Deferred<()>>>>,
    failures: RefCell<IndexMap<String, rt::Error>>,
    snapshot_waiters: RefCell<Vec<Deferred<()>>>,
}
impl FakeProfileAdapter {
    /// `new FakeProfileAdapter(agent)`.
    pub fn new(agent: AgentProfileAgentId) -> Rc<Self> {
        Self::with_options(agent, FakeProfileAdapterOptions::default())
    }

    /// `new FakeProfileAdapter(agent, options)`.
    pub fn with_options(agent: AgentProfileAgentId, options: FakeProfileAdapterOptions) -> Rc<Self> {
        Rc::new(Self {
            agent,
            items: RefCell::default(),
            instructions_text: RefCell::default(),
            calls: RefCell::default(),
            closed: Cell::new(0),
            paths: RefCell::new(options.paths.unwrap_or_else(|| vec![format!("/fake/{agent}/config")])),
            imported: RefCell::default(),
            exported_dirs: RefCell::default(),
            overrides: RefCell::default(),
            holds: RefCell::default(),
            failures: RefCell::default(),
            snapshot_waiters: RefCell::default(),
        })
    }

    /// The next call of `method` blocks until the returned deferred resolves.
    pub fn hold(&self, method: &str) -> Deferred<()> {
        let gate = Deferred::new();
        self.holds.borrow_mut().entry(method.to_owned()).or_default().push_back(gate.clone());
        gate
    }

    /// The next call of `method` fails with `error`.
    pub fn fail_next(&self, method: &str, error: impl Into<rt::Error>) {
        self.failures.borrow_mut().insert(method.to_owned(), error.into());
    }

    /// Resolves after the next `snapshot()` call has produced its result.
    pub fn next_snapshot(&self) -> Promise<()> {
        let waiter = Deferred::new();
        self.snapshot_waiters.borrow_mut().push(waiter.clone());
        waiter.promise()
    }

    async fn enter(&self, method: &str) -> rt::Result<()> {
        self.calls.borrow_mut().push(method.to_owned());
        let gate = self.holds.borrow_mut().get_mut(method).and_then(VecDeque::pop_front);
        if let Some(gate) = gate {
            gate.promise().await;
        }
        let failure = self.failures.borrow_mut().shift_remove(method);
        failure.map_or(Ok(()), Err)
    }

    fn info(&self) -> ProfileInstructionsInfo {
        let text = self.instructions_text.borrow();
        let length = str16::len(&text) as i64;
        ProfileInstructionsInfo {
            path: format!("/fake/{}/AGENTS.md", self.agent),
            exists: !text.is_empty(),
            bytes: length,
            lines: if text.is_empty() { 0 } else { text.split('\n').count() as i64 },
            revision: if text.is_empty() { String::new() } else { format!("text-{length}") },
            ..Default::default()
        }
    }

    fn has(&self, id: &str) -> bool {
        self.items.borrow().iter().any(|item| item.id == id)
    }

    fn item(&self, id: &str) -> rt::Result<ProfileItem> {
        self.items.borrow().iter().find(|item| item.id == id).cloned().ok_or_else(|| profile_errors::not_found(id).into())
    }

    /// TS `find(id, revision)`, and the change the caller makes to the item.
    fn edit(&self, id: &str, revision: &str, change: impl FnOnce(&mut ProfileItem)) -> rt::Result<()> {
        let mut items = self.items.borrow_mut();
        let item = items.iter_mut().find(|item| item.id == id).ok_or_else(|| profile_errors::not_found(id))?;
        if item.revision != revision {
            return Err(profile_errors::conflict().into());
        }
        change(item);
        Ok(())
    }
}
#[async_trait(?Send)]
impl ProfileAdapter for FakeProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        self.agent
    }
    async fn snapshot(&self) -> rt::Result<AdapterSnapshot> {
        self.enter("snapshot").await?;
        let result = AdapterSnapshot { instructions: self.info(), items: self.items.borrow().clone(), file_errors: Vec::new() };
        let waiters = self.snapshot_waiters.take();
        rt::next_tick(move || {
            for waiter in waiters {
                waiter.resolve(());
            }
        });
        Ok(result)
    }
    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail> {
        self.enter("readItem").await?;
        let item = self.item(id)?;
        Ok(ProfileItemDetail::Hook { item, hook: HookView { event: "Stop".to_owned(), command: "true".to_owned(), ..Default::default() } })
    }
    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        self.enter("create").await?;
        let name = draft_name(&draft);
        let id = format!("{}:{name}", draft.kind());
        if self.has(&id) && on_conflict == ProfileConflictPolicy::Fail {
            return Err(profile_errors::exists(&name).into());
        }
        self.items.borrow_mut().push(fake_item(draft.kind(), &name));
        Ok(changed(&id))
    }
    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult> {
        self.enter("update").await?;
        self.edit(id, revision, |item| {
            item.description = Some(format!("updated {}", draft.kind()));
            item.revision.push('+');
        })?;
        Ok(changed(id))
    }
    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        self.enter("setEnabled").await?;
        self.edit(id, revision, |item| item.enabled = enabled)?;
        Ok(changed(id))
    }
    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        self.enter("remove").await?;
        self.edit(id, revision, |_| ())?;
        self.items.borrow_mut().retain(|item| item.id != id);
        Ok(changed(id))
    }
    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse> {
        self.enter("readInstructions").await?;
        Ok(ProfileInstructionsResponse { text: self.instructions_text.borrow().clone(), info: self.info() })
    }
    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        self.enter("writeInstructions").await?;
        if revision != self.info().revision {
            return Err(profile_errors::conflict().into());
        }
        *self.instructions_text.borrow_mut() = text.to_owned();
        Ok(AdapterMutationResult::default())
    }
    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        let source = self.overrides.borrow().plugin_source.clone()?;
        Some(Box::pin(async move { source(marketplace.to_owned(), plugin.to_owned()).await }))
    }
    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        let names = self.overrides.borrow().keep_both_names.clone()?;
        Some(Box::pin(async move { names(requests.to_vec(), also_taken.cloned()).await }))
    }
    async fn export_item(&self, id: &str) -> rt::Result<PortableItem> {
        let export = self.overrides.borrow().export_item.clone();
        if let Some(exported) = export.and_then(|export| export(id)) {
            return exported.await;
        }
        self.enter("exportItem").await?;
        let item = self.item(id)?;
        match item.kind {
            ProfileItemKind::Skill => {
                let dir = fs::mkdtemp(&path::join(&[&os::tmpdir(), "orq-profile-export-"])).await?;
                fs::write_file(&path::join(&[&dir, "SKILL.md"]), format!("---\nname: {}\n---\nbody\n", item.name)).await?;
                self.exported_dirs.borrow_mut().push(dir.clone());
                Ok(PortableItem::Skill { name: item.name, dir })
            }
            ProfileItemKind::Command => Ok(PortableItem::Command { name: item.name, frontmatter: Default::default(), body: "do it".to_owned() }),
            ProfileItemKind::Mcp => Ok(PortableItem::Mcp {
                server: PortableMcpServer { name: item.name, transport: McpTransport::Stdio, command: Some("srv".to_owned()), ..Default::default() },
            }),
            kind => Err(profile_errors::invalid_item(format!("{kind} is not portable")).into()),
        }
    }
    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        self.enter("importItem").await?;
        let name = item.name().to_owned();
        let kind = match item.kind() {
            ProfileCopyableKind::Mcp => ProfileItemKind::Mcp,
            ProfileCopyableKind::Skill => ProfileItemKind::Skill,
            ProfileCopyableKind::Command => ProfileItemKind::Command,
        };
        let id = format!("{kind}:{name}");
        if self.has(&id) && on_conflict == ProfileConflictPolicy::Fail {
            return Err(profile_errors::exists(&name).into());
        }
        self.imported.borrow_mut().push(item);
        self.items.borrow_mut().push(fake_item(kind, &name));
        Ok(changed(&id))
    }
    fn watch_paths(&self) -> Vec<String> {
        self.paths.borrow().clone()
    }
    async fn close(&self) -> rt::Result<()> {
        self.closed.set(self.closed.get() + 1);
        Ok(())
    }
}
