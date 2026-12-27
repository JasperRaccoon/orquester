//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/AbsolutePathBuf.ts

/// A path that is guaranteed to be absolute and normalized (though it is not
/// guaranteed to be canonicalized or exist on the filesystem).
///
/// IMPORTANT: When deserializing an `AbsolutePathBuf`, a base path must be set
/// using [AbsolutePathBufGuard::new]. If no base path is set, the
/// deserialization will fail unless the path being deserialized is already
/// absolute.
pub type AbsolutePathBuf = String;
