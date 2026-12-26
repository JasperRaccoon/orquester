//! Port of apps/daemon/src/desktops/control.ts
//!
//! Who controls a desktop's input: the rules as pure functions. The automation service (`automation_service.rs`) holds each
//! desktop's control (runtime only, none after a daemon restart) and the timer that lets an agent's control lapse.
//!
//! TS tells "unchanged" by object identity; here it is `==`: a control these functions make anew always differs from the one given.
use orq_api_5::api_pkg::{DesktopActor, DesktopControl, DesktopController};

/// The same agent: the same chat, or (external clients carry no id) the same label.
pub fn same_actor(a: Option<&DesktopActor>, b: Option<&DesktopActor>) -> bool {
    todo!()
}

/// An agent's input action: control passes to that agent (unchanged, `since` included, when it already holds it), or `None` (TS
/// `{ ok: false }`): refused while the user has control. Reads never come here: they work whoever controls the desktop. `now`: ISO.
pub fn agent_input_control(control: Option<&DesktopControl>, actor: &DesktopActor, now: &str) -> Option<DesktopControl> {
    todo!()
}

/// `PUT control`: `user` takes over (remembering the agent it took control from), `agent` gives it back to the last agent (clears it
/// when there is none), `None` clears it. Unchanged control is returned as is.
pub fn requested_control(control: Option<&DesktopControl>, controller: Option<DesktopController>, now: &str) -> Option<DesktopControl> {
    todo!()
}
