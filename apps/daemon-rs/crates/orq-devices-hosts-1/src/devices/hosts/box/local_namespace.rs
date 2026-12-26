//! Port of apps/daemon/src/devices/hosts/box/local-namespace.ts: a local integration box with an isolated device filesystem.
//! Production sees its ordinary remote paths; only this `BoxConnection` boundary maps them into an existing throwaway root.
use indexmap::IndexSet;
use orq_boxes_1::boxes::contracts::{BoxExecOptions, BoxFileData, BoxProcess, BoxProcessEvents};
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, LocalExec, local_box_connection};
use orq_boxes_github_1::boxes::github::device_cache::BOX_DEVICES_DIR;
use rt::fs::{MkdirOptions, sync};
use rt::json::{self, Value};
use rt::os::tmpdir;
use rt::path::{dirname, join, resolve};
use rt::process::{Signal, node_path};
use rt::stream::{Readable, Transform, TransformOptions, Writable};
use rt::{Env, Error, LocalBoxFuture, Regex, Result};
use std::cell::RefCell;
use std::rc::Rc;

rt::string_enum! {
    /// Whose remote filesystem layout a local device box stands in for: a rented runner's, or an owner's own machine's.
    pub enum IsolatedDeviceBoxProvider {
        Blacksmith = "blacksmith",
        Byo = "byo",
    }
}

/// The argument of [`isolated_device_box`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolatedDeviceBoxInput {
    /// An existing directory under the temporary root.
    pub root: String,
    pub box_id: String,
    pub provider: IsolatedDeviceBoxProvider,
}

/// The two views of the device files: the paths production uses, and the real ones under `root`.
struct Namespace {
    root: String,
    virtual_root: String,
    own_root: String,
    aliases: [Regex; 2],
    isolated_env: Env,
}
impl Namespace {
    fn local(&self, value: &str) -> String {
        self.aliases.iter().fold(value.to_owned(), |text, alias| alias.replace(&text, &self.root))
    }
    fn remote(&self, value: &str) -> String {
        value.replace(&self.root, &self.virtual_root)
    }
    fn safe(&self, value: &Value) -> Result<()> {
        let json = json::stringify(value);
        let text = json.replace(&self.root, "<isolated-root>");
        if text.contains("/var/lib/orquester") || text.contains(&self.own_root) || json.contains(&format!("{}/..", self.root)) {
            return Err(Error::new("Refusing a local device operation outside its isolated filesystem namespace"));
        }
        Ok(())
    }
    fn within(&self, path: &str) -> bool {
        path == self.root || path.starts_with(&format!("{}/", self.root))
    }
    fn target(&self, path: &str) -> Result<String> {
        let mapped = resolve(&[&self.local(path)]);
        if !self.within(&mapped) {
            return Err(Error::new("Device files must stay in the isolated root"));
        }
        let mut existing = mapped.clone();
        while let Err(error) = sync::lstat(&existing) {
            if error.code() != Some("ENOENT") {
                return Err(error);
            }
            existing = dirname(&existing);
        }
        if !self.within(&sync::realpath(&existing)?) {
            return Err(Error::new("Device file symlinks must stay in the isolated root"));
        }
        Ok(mapped)
    }
    /// A byte stream with the real root renamed. NUL-separated `/proc` data passes unchanged. A possible path prefix is kept
    /// across chunks: replacing only within a chunk can break process-identity checks.
    fn output(&self) -> Transform {
        let (needle, replacement) = (self.root.clone().into_bytes(), self.virtual_root.clone().into_bytes());
        let carry: Rc<RefCell<Vec<u8>>> = Rc::default();
        let rest = carry.clone();
        Transform::new(
            TransformOptions::new()
                .transform(move |_, chunk, done| {
                    let mut bytes = carry.take();
                    bytes.extend_from_slice(&chunk);
                    let limit = (bytes.len() + 1).saturating_sub(needle.len());
                    let mut out = Vec::with_capacity(bytes.len());
                    let mut cursor = 0;
                    while let Some(at) = bytes[cursor..].windows(needle.len()).position(|part| part == needle) {
                        out.extend_from_slice(&bytes[cursor..cursor + at]);
                        out.extend_from_slice(&replacement);
                        cursor += at + needle.len();
                    }
                    let end = cursor.max(limit);
                    out.extend_from_slice(&bytes[cursor..end]);
                    carry.replace(bytes.split_off(end));
                    if out.is_empty() { done.ok() } else { done.push(out) }
                })
                .flush(move |_, done| {
                    let rest = rest.take();
                    if rest.is_empty() { done.ok() } else { done.push(rest) }
                }),
        )
    }
    fn translated(&self, source: &Readable) -> Readable {
        let output = self.output();
        let to = output.clone();
        source.once_error(move |error| to.destroy_with(error.clone()));
        source.pipe(&output);
        output.as_readable().clone()
    }
    fn exec(&self, exec: &LocalExec, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        let mut env = self.isolated_env.clone();
        for (key, value) in options.env.iter().flatten() {
            env.insert(key.clone(), self.local(value));
        }
        let ours = rt::env::all().into_keys().filter(|key| !env.contains_key(key));
        let env_unset: IndexSet<String> = ours.chain(options.env_unset.iter().flatten().cloned()).collect();
        let mapped = BoxExecOptions {
            command: self.local(&options.command),
            args: options.args.iter().map(|arg| self.local(arg)).collect(),
            cwd: Some(self.target(options.cwd.as_deref().unwrap_or(&self.root))?),
            env: Some(env),
            env_unset: Some(env_unset.into_iter().collect()),
            ..options
        };
        let detach = mapped.detach.as_ref().map(|detach| &detach.proc_id);
        self.safe(&serde_json::json!([mapped.command, mapped.args, mapped.cwd, mapped.env, mapped.env_unset, detach]))?;
        let child = exec(mapped)?;
        let (stdout, stderr) = (self.translated(&child.stdout()), self.translated(&child.stderr()));
        Ok(Rc::new(TranslatedProcess { child, stdout, stderr }))
    }
}

/// A process whose output names the paths production uses.
struct TranslatedProcess {
    child: Rc<dyn BoxProcess>,
    stdout: Readable,
    stderr: Readable,
}
impl BoxProcess for TranslatedProcess {
    fn stdin(&self) -> Writable {
        self.child.stdin()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone()
    }
    fn pid(&self) -> Option<i64> {
        self.child.pid()
    }
    fn proc_id(&self) -> Option<&str> {
        self.child.proc_id()
    }
    fn exit_code(&self) -> Option<i64> {
        self.child.exit_code()
    }
    fn signal_code(&self) -> Option<String> {
        self.child.signal_code()
    }
    fn killed(&self) -> bool {
        self.child.killed()
    }
    fn output_offset(&self) -> Option<i64> {
        self.child.output_offset()
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        self.child.kill(signal)
    }
    fn resize(&self, cols: i64, rows: i64) {
        self.child.resize(cols, rows);
    }
    fn events(&self) -> &BoxProcessEvents {
        self.child.events()
    }
}

/// Every string in `value`, through `text`; keys stay.
fn map(value: &mut Value, text: &dyn Fn(&str) -> String) {
    match value {
        Value::String(string) => *string = text(string),
        Value::Array(items) => items.iter_mut().for_each(|item| map(item, text)),
        Value::Object(fields) => fields.values_mut().for_each(|item| map(item, text)),
        _ => {}
    }
}

fn refuse<T: 'static>(message: &'static str) -> LocalBoxFuture<'static, Result<T>> {
    Box::pin(async move { Err(Error::new(message)) })
}

/// A connection to this machine whose device paths live under `input.root`. Its methods are replaced on the double itself, so a test
/// can wrap them further (`connection.exec.replace(..)`). Refuses a root outside the temporary directories, and any operation that
/// leaves it.
pub fn isolated_device_box(input: IsolatedDeviceBoxInput) -> Result<Rc<LocalBoxConnection>> {
    let root = sync::realpath(&input.root)?;
    let throwaway = [sync::realpath(&tmpdir())?, "/var/lib/orquester/tmp".to_owned()].iter().any(|base| root.starts_with(&format!("{base}/")));
    if !rt::re!(r"^[A-Za-z0-9_./-]+$").test(&root) || !throwaway {
        return Err(Error::new("A local device box needs a separate throwaway directory under the temporary root"));
    }
    let isolated_env: Env = [
        ("PATH", format!("{}:/usr/bin:/bin", dirname(&node_path()))),
        ("LANG", "C.UTF-8".to_owned()),
        ("HOME", join(&[&root, "home"])),
        ("TMPDIR", join(&[&root, "tmp"])),
        ("npm_config_cache", join(&[&root, "cache", "npm"])),
    ]
    .map(|(key, value)| (key.to_owned(), value))
    .into();
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some(input.box_id), ..Default::default() });
    let own_root = join(&[&connection.sys.borrow().home, ".orquester", "devices"]);
    let virtual_root = if input.provider == IsolatedDeviceBoxProvider::Byo { own_root.clone() } else { BOX_DEVICES_DIR.to_owned() };
    let alias = |path: &str| Regex::new(&format!("{}(?![A-Za-z0-9_.-])", rt::re!(r"[.*+?^${}()|[\]\\]", "g").replace(path, r"\$&")), "g");
    let aliases = [alias(BOX_DEVICES_DIR)?, alias(&own_root)?];
    let space = Rc::new(Namespace { root, virtual_root, own_root, aliases, isolated_env });
    for key in ["HOME", "TMPDIR", "npm_config_cache"] {
        sync::mkdir(&space.target(&space.isolated_env[key])?, MkdirOptions::RECURSIVE.mode(0o700))?;
    }
    let (exec, to) = (connection.exec.borrow().clone(), space.clone());
    connection.exec.replace(Rc::new(move |options| to.exec(&exec, options)));
    let (request, to) = (connection.request.borrow().clone(), space.clone());
    connection.request.replace(Rc::new(move |method, params, options| {
        let (request, to) = (request.clone(), to.clone());
        Box::pin(async move {
            let mut mapped = params;
            map(&mut mapped, &|text| to.local(text));
            to.safe(&mapped)?;
            if method.starts_with("fs.") {
                for key in ["path", "from", "to", "target"] {
                    if let Some(Value::String(path)) = mapped.get_mut(key) {
                        *path = to.target(path)?;
                    }
                }
            }
            let mut answer = request(method, mapped, options).await?;
            map(&mut answer, &|text| to.remote(text));
            Ok(answer)
        })
    }));
    let (read_file, to) = (connection.read_file.borrow().clone(), space.clone());
    connection.read_file.replace(Rc::new(move |path, options| {
        let (read_file, to) = (read_file.clone(), to.clone());
        Box::pin(async move { Ok(to.translated(&read_file(to.target(&path)?, options).await?)) })
    }));
    let write_file = connection.write_file.borrow().clone();
    connection.write_file.replace(Rc::new(move |path, data, options| {
        let (write_file, to) = (write_file.clone(), space.clone());
        Box::pin(async move {
            let data = match data {
                BoxFileData::Text(text) => BoxFileData::Text(to.local(&text)),
                data => data,
            };
            write_file(to.target(&path)?, data, options).await
        })
    }));
    // These integrations never need extraction or a raw channel around the namespace checks.
    connection.read_tar.replace(Rc::new(|_, _| refuse("No tar reads in an isolated device box")));
    connection.write_tar.replace(Rc::new(|_, _, _| refuse("No tar writes in an isolated device box")));
    connection.request_raw.replace(Rc::new(|_, _, _| refuse("No untyped operations in an isolated device box")));
    connection.open_channel.replace(Rc::new(|_| refuse("No raw channels in an isolated device box")));
    Ok(connection)
}
