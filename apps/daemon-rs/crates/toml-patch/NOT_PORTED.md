# Not ported

- **Temporal** (`temporal.ts` and its tests, `ParseOptions.temporal`): Node 24 has no `Temporal`. With `temporal: true` a
  document with a date fails with the package's own error, as it does in the daemon.
- **`@decimalturn/toml-patch/smol-toml-date`** and **`patch-lite`**: other entry points the daemon does not import, with `patch-lite*.test.ts`,
  `roundtrip.parse-patch-lite.test.ts` and `smol-toml-compat.test.ts`.
- **`surrogate-validation.test.ts`** and the other tests that pass half of a surrogate pair, which a Rust string cannot hold.
- **Tests of internal functions** (cursor, tokenizer, writer, formatter…): recorded through the public calls they end in;
  `tests/oracle/record.mjs` records every `parse`, `stringify` and `patch` call of the package's suite, and the tree of every
  `TomlDocument` it makes.
- **Editing a `TomlDocument`** (`patch`, `update`, `overwrite`, and its text, value and parse options): the daemon only
  looks at the tree of `parseDocument` and edits through `patch`.
- **The `updateOrder` option** (`update-order.ts`): the daemon never asks for keys to be reordered.
