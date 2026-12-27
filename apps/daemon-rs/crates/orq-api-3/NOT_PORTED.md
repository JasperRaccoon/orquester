# Not ported

- `packages/api/src/repo-identities.ts`, `isSingleEmoji`: the branch taken where `Intl.Segmenter` is missing (older browsers).
  Node always has the segmenter, as `rt::intl::graphemes` is always here, so the daemon can never take it.
- `packages/api/src/repo-identities.test.ts`, "falls back to a conservative check instead of throwing": it deletes
  `Intl.Segmenter` to reach that branch. Its three extra inputs are checked against the segmenter in `repo_identities_test.rs`.
