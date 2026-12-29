//! Port of apps/daemon/src/machines/wiring.test.ts, on [`NicReports`]: what [`create_daemon_machines`] gives the hub's link changes to.
use super::*;
use orq_boxes_client_1::boxes::testing::{LocalBoxConnectionOptions, local_box_connection};

/// "a box's NIC reports are listened to only while it is connected: a destroyed box leaves no listener behind"
#[rt::test]
async fn a_boxs_nic_reports_are_listened_to_only_while_it_is_connected() {
    let connection = local_box_connection(LocalBoxConnectionOptions { box_id: Some("box-1".into()), ..Default::default() });
    let reports = Rc::new(Cell::new(0));
    let (link, seen) = (connection.clone(), reports.clone());
    let nics = NicReports::new(Rc::new(move |_| Some(link.clone())), Rc::new(move |_, _| seen.set(seen.get() + 1)));
    // How many reports one event of the box makes.
    let heard = || {
        reports.set(0);
        connection.emit_event(BOX_NICS_EVENT, &json!({ "nics": [] }));
        reports.get()
    };

    nics.on_connection_change("box-1", true);
    nics.on_connection_change("box-1", true);
    assert_eq!(heard(), 1);
    nics.on_connection_change("box-1", false);
    assert_eq!((heard(), nics.listeners.borrow().len()), (0, 0));
    nics.on_connection_change("box-1", true);
    assert_eq!(heard(), 1);
}
