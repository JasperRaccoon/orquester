//! Port of apps/daemon/src/devices/hosts/box/local-namespace.ts: a local integration box with an isolated device filesystem.
//! Production sees its ordinary remote paths; only this `BoxConnection` boundary maps them into an existing throwaway root.
use orq_boxes_client_1::boxes::testing::LocalBoxConnection;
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

/// A connection to this machine whose device paths live under `input.root`. Its methods are replaced on the double itself, so a test
/// can wrap them further (`connection.exec.replace(..)`). Refuses a root outside the temporary directories, and any operation that
/// leaves it.
pub fn isolated_device_box(input: IsolatedDeviceBoxInput) -> rt::Result<Rc<LocalBoxConnection>> {
    todo!()
}
