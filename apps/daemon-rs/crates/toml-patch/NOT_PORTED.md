# Not ported

- **Temporal** (`temporal.ts` and its tests, `ParseOptions.temporal`): Node 24 has no `Temporal`. With `temporal: true` a
  document with a date fails with the package's own error, as it does in the daemon.
- **`@decimalturn/toml-patch/smol-toml-date`** and **`patch-lite`**: other entry points the daemon does not import, with `patch-lite*.test.ts`,
  `roundtrip.parse-patch-lite.test.ts` and `smol-toml-compat.test.ts`.
- **`surrogate-validation.test.ts`** and the other tests that pass half of a surrogate pair, which a Rust string cannot hold.
- **Tests of internal functions** (cursor, tokenizer, writer, formatter…): recorded through the public calls they end in;
  `tests/oracle/record.mjs` records every `parse`, `stringify`, `patch` and `TomlDocument` call of the package's suite.
- **A table below a date** (`x = 1979-05-27` with `[x.y]`, not valid TOML): the package accepts it, and stores the table on the
  syntax tree's own `Date`. `TomlDocument` therefore fails with `Cannot add to static array`/`Value already defined` the
  second time it reads that tree (for example in `patch` after `toJsObject`). Here every read is like the first.
