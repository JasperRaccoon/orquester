# Not ported

- `packages/api/src/repo-identities.ts`, `isSingleEmoji`: the branch taken where `Intl.Segmenter` is missing (older browsers).
  Node always has the segmenter, as `rt::intl::graphemes` is always here, so the daemon can never take it.
- `packages/api/src/repo-identities.test.ts`, "falls back to a conservative check instead of throwing": it deletes
  `Intl.Segmenter` to reach that branch. Its three extra inputs are checked against the segmenter in `repo_identities_test.rs`.

Exports of `devices.ts` left out:

- `deviceProfilesFor` and `DEVICE_HOST_KINDS`: only `packages/ui` uses them.
- `isDevicePlatform`, `isDeviceLeaseState`, `isDeviceController`, `isDeviceActionKind`, `DEVICE_LEASE_STATES` and `ANDROID_ABIS`: the enums'
  `from_name` and `ALL` are the same check and list.
- `DEVICES_HOSTS_EVENT`, `DEVICES_LEASE_EVENT`, `DEVICES_LEASE_CLOSED_EVENT`, `DEVICES_ACTION_EVENT`, `DEVICES_SETUP_EVENT`,
  `DEVICES_SETTINGS_EVENT` and `DEVICES_POOL_EVENT`: the variants of `DevicesEventType`.
