//! What the port adds to apps/daemon/src/boxes/temporary/tools.test.ts (ported in `orq-boxes-remote-2`, above the crates it needs).
use super::*;
use crate::boxes::temporary::testing::{FakeForwardingHub, FakeTemporaryBoxes, box_summary};
use orq_api_5::api_pkg::AgentPrincipal;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnection, LocalBoxConnectionOptions, local_box_connection};
use rt::testing::{TempDir, temp_dir};

/// The box service with `chat-a`'s ready `box-a`, played on this machine in `project`'s directory.
struct World {
    tools: Rc<TemporaryBoxTools>,
    link: Rc<LocalBoxConnection>,
    project: String,
    _temp: TempDir,
}
impl World {
    fn new() -> Self {
        let temp = temp_dir("boxes-temporary-1-");
        let project = fs::sync::realpath(temp.path()).unwrap();
        let link = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-a".into()), ..Default::default() });
        let boxes = FakeTemporaryBoxes::new().add(box_summary(|summary| summary.id = "box-a".into()));
        let tools = TemporaryBoxTools::new(Default::default());
        tools.connect(TemporaryBoxesConnection::new(boxes, FakeForwardingHub::new("box-a", link.clone())));
        Self { tools, link, project, _temp: temp }
    }
    fn by(&self) -> BoxCallOptions {
        let agent = AgentPrincipal { thread_id: "chat-a".into(), project_path: self.project.clone(), agent: None, title: None, exchange: None };
        BoxCallOptions { principal: Some(CallerPrincipal::Agent(agent)), signal: None }
    }
}

/// A forward that failed is forgotten by the time its refusal is read: asking again at once opens it anew.
#[rt::test]
async fn a_failed_forward_is_made_again_at_once() {
    let world = World::new();
    let asked = Rc::new(Cell::new(0));
    let (count, opening) = (asked.clone(), world.link.forward_to_host.borrow().clone());
    world.link.forward_to_host.replace(Rc::new(move |port, options| {
        count.set(count.get() + 1);
        if count.get() > 1 {
            return opening(port, options);
        }
        Box::pin(async {
            for _ in 0..3 {
                rt::promise::tick().await;
            }
            Err(Error::new("the box is busy"))
        })
    }));
    // Both calls are one task's, as a chat's are: nothing else runs between the refusal and the second call.
    let (tools, by) = (world.tools.clone(), world.by());
    let calls = rt::spawn(async move {
        rt::promise::tick().await;
        let refused = tools.forward_port("box-a", 3000, by.clone()).await.unwrap().unwrap_err();
        (refused.code, refused.message, tools.forward_port("box-a", 3000, by).await.unwrap())
    });
    let (code, message, opened) = calls.await;
    assert_eq!((code.as_str(), message.as_str()), ("BOX_FORWARD_FAILED", "The port could not be forwarded: the box is busy"));
    let opened = opened.unwrap();
    assert_eq!((opened.box_port, asked.get()), (3000, 2));
    world.tools.shutdown().await;
}
