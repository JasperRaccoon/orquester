# TypeScript exports under another form

- `readablePart` of `opencode/protocol.ts`: reading an `OpenCodePart` leaves out a field of another type by itself; the history projection
  (`orq-adapter-opencode-1`) reads the stored `Value` the same way.
