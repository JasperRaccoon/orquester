Every test is ported.

Exports left out:

- `apps/daemon/src/knowledge/install/testing.ts`, `tempRoot`: an `mkdtemp` under the system's temporary directory; the tests use
  `rt::testing::temp_dir`.
- `apps/daemon/src/knowledge/store/errors.ts`, `notifyListeners`: it goes on past a listener that throws. The listeners here are `Fn(&T)` on an
  `rt::events::Emitter`: they return nothing, so none can fail and stop the ones after it, and each reports its own errors.
- `apps/daemon/src/knowledge/store/fs.ts`, `jsonOrUndefined`: `rt::json::parse` answers a `Result`, which the validators read as it is.
