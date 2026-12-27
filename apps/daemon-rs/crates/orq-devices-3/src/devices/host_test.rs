//! Port of apps/daemon/src/devices/host.test.ts (`host.rs` is in orq-devices-1; its fake host is here).
use super::testing::FakeDeviceHost;
use orq_api_5::api_pkg::{DeviceHostKind, DeviceHostStreamInfo, DevicePlatform};
use orq_devices_1::devices::host::device_host_summary;
use std::rc::Rc;

/// a host summary carries its stream capabilities when the host states them
#[test]
fn a_summary_carries_the_stream_capabilities() {
    let android = FakeDeviceHost::local();
    assert_eq!(device_host_summary(&*android).stream, None, "a host that says nothing: no field (the panel assumes MJPEG for iOS)");
    for (id, kind, label, ios_h264) in [("box:vm", DeviceHostKind::Box, "Mac host", false), ("box:mac", DeviceHostKind::Byo, "Studio Mac", true)] {
        let host = FakeDeviceHost::new(id, kind, &[DevicePlatform::Ios], label);
        host.stream_capabilities.replace(Some(Rc::new(move || Some(DeviceHostStreamInfo { ios_h264 }))));
        assert_eq!(device_host_summary(&*host).stream, Some(DeviceHostStreamInfo { ios_h264 }));
    }
}
