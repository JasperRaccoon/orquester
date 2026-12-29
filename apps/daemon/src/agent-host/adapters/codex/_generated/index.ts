// Barrel for the generated `codex app-server` protocol bindings.
// ./protocol is the part of the generator output this program uses, verbatim; ./meta.ts is derived from the same output.
// See ./README.md for the exact regeneration commands.
//
// Usage:
//   import { type CodexProtocol, SERVER_REQUEST_METHODS } from "…/_generated";
//   type StartParams = CodexProtocol.v2.ThreadStartParams;

export type * as CodexProtocol from "./protocol";
export * from "./meta";
