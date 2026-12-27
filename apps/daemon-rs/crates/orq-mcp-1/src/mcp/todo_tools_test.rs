//! Not in the TS suite, whose todo-tools.test.ts needs the daemon's routes and is ported in the crate that has them: an answer TS
//! only casts is read leniently, never refused.
use super::super::result::to_safe_tool_error;
use super::*;
use async_trait::async_trait;
use orq_api_5::api_pkg::HtmlRenderReference;
use orq_contracts_1::mcp::daemon_api_contract::{
    DaemonEventListener, DaemonOutcome, HtmlPreview, HtmlPreviewRequest, HtmlRenderPublishRequest, UploadAttachmentMeta, UploadAttachmentResponse,
};
use rt::events::Subscription;
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;

/// GET answers `lists`, everything else `answer`, all with a 200.
struct FakeApi {
    root: TempDir,
    lists: Value,
    answer: Value,
    /// The writes: method, path and body.
    writes: RefCell<Vec<(DaemonMethod, String, Option<Value>)>>,
}

fn fake_api(lists: Value, answer: Value) -> FakeApi {
    let root = temp_dir("todo-tools-fake-");
    root.write("w/file", "");
    FakeApi { root, lists, answer, writes: RefCell::default() }
}

#[async_trait(?Send)]
impl DaemonApi for FakeApi {
    async fn request(&self, method: DaemonMethod, path: &str, opts: DaemonRequestOptions) -> rt::Result<DaemonResponse> {
        if method == DaemonMethod::Get {
            return Ok(DaemonResponse { status: 200, body: self.lists.clone() });
        }
        self.writes.borrow_mut().push((method, path.into(), opts.body));
        Ok(DaemonResponse { status: 200, body: self.answer.clone() })
    }
    async fn upload_attachment(&self, _: &str, _: UploadAttachmentMeta, _: Readable) -> rt::Result<UploadAttachmentResponse> {
        Err(rt::Error::new("unused"))
    }
    fn subscribe(&self, _: DaemonEventListener) -> Subscription {
        Subscription::new(|| ())
    }
    async fn publish_html_render(&self, _: HtmlRenderPublishRequest) -> rt::Result<DaemonOutcome<HtmlRenderReference>> {
        Err(rt::Error::new("unused"))
    }
    async fn preview_html_render(&self, _: HtmlPreviewRequest) -> rt::Result<DaemonOutcome<HtmlPreview>> {
        Err(rt::Error::new("unused"))
    }
    fn fs_root(&self) -> String {
        self.root.path().into()
    }
    fn workspaces_dir(&self) -> String {
        self.root.path().into()
    }
}

fn workspace() -> TodoSelector {
    TodoSelector { workspace: "w".into(), project: None }
}

/// One odd record loses neither the other lists nor the writes to them.
#[rt::test]
async fn an_odd_record_hides_no_list_and_blocks_no_write() {
    let listed = json!([
        { "id": 7, "name": null, "scope": "galaxy", "body": "- [ ] odd" },
        { "id": "t1", "name": "L", "scope": "project", "refKey": "w", "body": "- [ ] a", "createdAt": "c", "updatedAt": "u", "extra": 1 }
    ]);
    let api = fake_api(listed, json!({ "id": "t1", "item": "a", "checked": true, "body": 5 }));
    let lists = list_todo_lists(&api, &workspace()).await.unwrap();
    assert_eq!(lists[0], TodoProjection { body: "- [ ] odd".into(), ..Default::default() });
    let whole = json!({ "id": "t1", "name": "L", "scope": "project", "body": "- [ ] a", "createdAt": "c", "updatedAt": "u" });
    assert_eq!(json::stringify(&lists[1]), json::stringify(&whole));

    let toggled = toggle_todo_item(&api, &workspace(), "t1", TodoItemRef::Index(1.0), None).await.unwrap();
    assert_eq!(toggled, TodoToggleResult { id: "t1".into(), item: "a".into(), checked: true, body: String::new() });
    let patch = UpdateTodoRequest { name: Some("N".into()), body: None };
    assert_eq!(update_todo_list(&api, &workspace(), "t1", patch).await.unwrap().id, "t1");
    assert!(delete_todo_list(&api, &workspace(), "t1").await.unwrap().deleted);
    let sent = [
        (DaemonMethod::Post, "/api/todos/t1/toggle".to_string(), Some(json!({ "item": 1 }))),
        (DaemonMethod::Put, "/api/todos/t1".to_string(), Some(json!({ "name": "N" }))),
        (DaemonMethod::Delete, "/api/todos/t1".to_string(), None),
    ];
    assert_eq!(*api.writes.borrow(), sent);

    // An id is matched as a string only, and a record without one is no list's.
    for id in ["7", ""] {
        let refused = delete_todo_list(&api, &workspace(), id).await.unwrap_err();
        assert_eq!(refused.code(), Some("NOT_FOUND"), "{id:?}");
    }
    assert_eq!(api.writes.borrow().len(), 3);
}

/// Lists that are no array are none; a success without a record is an internal error, as reading a field of `null` is in JS.
#[rt::test]
async fn a_success_without_a_record_is_an_internal_error() {
    let api = fake_api(json!({ "todos": [] }), Value::Null);
    assert_eq!(list_todo_lists(&api, &workspace()).await.unwrap(), []);
    let error = create_todo_list(&api, &workspace(), "N").await.unwrap_err();
    assert_eq!(error.to_string(), "TypeError: Cannot read properties of null (reading 'id')");
    assert_eq!(to_safe_tool_error(&error).structured_content.code, "INTERNAL");
    let body = json!({ "scope": "workspace", "refKey": "w", "name": "N" });
    assert_eq!(*api.writes.borrow(), [(DaemonMethod::Post, "/api/todos".to_string(), Some(body))]);
}
