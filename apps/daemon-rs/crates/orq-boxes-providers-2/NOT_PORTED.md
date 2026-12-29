Every test is ported.

# Cases inside ported tests that Rust types cannot hold

- `boxes/providers/blacksmith.test.ts`, "dispatchDeviceCacheWarm starts the device-cache workflow; …": the refusal of `os: "windows"`. TS writes
  `"windows" as "linux"`; `BlacksmithOs` is an enum of `linux` and `macos` here.
