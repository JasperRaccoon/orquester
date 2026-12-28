//! Port of apps/daemon/src/agent-host/adapters/grok/box-launch.test.ts
//!
//! Grok in a box: the config file a server's definition is read from (`read_config_source`): a box file is read with a length (the stat's size),
//! and one past the size cap is not read at all.
use super::*;
use async_trait::async_trait;
use orq_api_1::api_pkg::box_protocol::{BoxChannelSpec, BoxDetachedProcInfo, BoxSysInfo};
use orq_boxes_1::boxes::contracts::{
    BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxReadTarOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use rt::events::Subscription;
use rt::stream::{Duplex, Readable};
use std::cell::RefCell;

/// A Windows box (its paths map to the host only under `C:\orq`), whose one file is `content`.
struct WindowsBox {
    content: String,
    size: i64,
    reads: RefCell<Vec<(String, Option<i64>)>>,
}

fn windows_box(content: &str, size: Option<i64>) -> Rc<WindowsBox> {
    Rc::new(WindowsBox { content: content.to_owned(), size: size.unwrap_or(content.len() as i64), reads: RefCell::default() })
}

#[async_trait(?Send)]
impl BoxConnection for WindowsBox {
    fn box_id(&self) -> &str {
        "box"
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        unreachable!()
    }
    fn paths(&self) -> BoxPathMap {
        BoxPathMap::WindowsPrefix { prefix: r"C:\orq".to_owned() }
    }
    fn connected(&self) -> bool {
        true
    }
    fn agent_version(&self) -> String {
        unreachable!()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        unreachable!()
    }
    async fn request_raw(&self, method: &str, params: Value, _: BoxRequestOptions) -> Result<Value> {
        assert_eq!(method, "fs.stat");
        Ok(json!({ "path": params["path"], "kind": "file", "size": self.size, "mode": 0o644, "mtimeMs": 0, "identity": null }))
    }
    fn exec(&self, _: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        unreachable!()
    }
    fn attach(&self, _: &str, _: i64) -> Result<Rc<dyn BoxProcess>> {
        unreachable!()
    }
    async fn open_tcp(&self, _: u16, _: Option<&str>) -> Result<Duplex> {
        unreachable!()
    }
    async fn forward_to_host(&self, _: u16, _: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        unreachable!()
    }
    async fn open_channel(&self, _: BoxChannelSpec) -> Result<Duplex> {
        unreachable!()
    }
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.reads.borrow_mut().push((path.to_owned(), options.length));
        Ok(Readable::from_chunks([self.content.clone()]))
    }
    async fn write_file(&self, _: &str, _: BoxFileData, _: BoxWriteFileOptions) -> Result<()> {
        unreachable!()
    }
    async fn read_tar(&self, _: &str, _: BoxReadTarOptions) -> Result<Readable> {
        unreachable!()
    }
    async fn write_tar(&self, _: &str, _: Readable, _: BoxWriteTarOptions) -> Result<()> {
        unreachable!()
    }
    fn on_event(&self, _: &str, _: Rc<dyn Fn(&Value)>) -> Subscription {
        unreachable!()
    }
    fn on_status(&self, _: Rc<dyn Fn(bool)>) -> Subscription {
        unreachable!()
    }
}

const CONFIG: &str = r"C:\Users\box\.grok\config.toml";

async fn read(machine: &Rc<WindowsBox>) -> Option<ConfigSource> {
    let connection: Rc<dyn BoxConnection> = machine.clone();
    read_config_source(&machine.paths(), &connection, CONFIG).await
}

/// a box config file is read with the stat's size as its length
#[rt::test]
async fn a_box_config_file_is_read_with_the_stats_size() {
    let machine = windows_box("[mcp_servers.x]\ncommand = \"x\"\n", None);
    let text = "[mcp_servers.x]\ncommand = \"x\"\n".to_owned();
    assert_eq!(read(&machine).await, Some(ConfigSource { text, on_host: false }));
    assert_eq!(*machine.reads.borrow(), [(CONFIG.to_owned(), Some(30))]);
}

/// a box config file past the cap is not read
#[rt::test]
async fn a_box_config_file_past_the_cap_is_not_read() {
    let machine = windows_box("{}", Some(2 * 1024 * 1024));
    assert_eq!(read(&machine).await, None);
    assert!(machine.reads.borrow().is_empty());
}

/// a box that sends more than the cap is cut off
#[rt::test]
async fn a_box_that_sends_more_than_the_cap_is_cut_off() {
    let machine = windows_box(&"x".repeat(1024 * 1024 + 10), Some(10));
    assert_eq!(read(&machine).await, None);
}
