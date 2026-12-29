`message-liveness.ts` and its tests are client code: the clients decide which message reads as still being written, the daemon
keeps the flag as the log has it. `plan/units.json` lists them under `typescript-only`. Every other test is ported.
