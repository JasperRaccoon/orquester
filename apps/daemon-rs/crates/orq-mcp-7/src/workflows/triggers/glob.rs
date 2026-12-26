//! Port of apps/daemon/src/workflows/triggers/glob.ts
//!
//! Automated workflows, branch/tag name globs for the git triggers (spec §6.2).
//!
//! The config package's glob is a PATH matcher (an unanchored term is `**/term`, a metachar-free term also matches everything beneath it),
//! which is wrong for a ref name: `feature/*` must not match `x/feature/y`, and `main` must not match `main/old`. This one is anchored at
//! both ends:
//!
//!   `*`   any run of characters except `/`
//!   `**`  any run of characters, `/` included
//!   `?`   one character except `/`
//!
//! No character classes, no braces, no escapes. Matching is a bounded dynamic programme over the pattern's tokens (O(pattern × name), both
//! capped), never a RegExp built from user text, so a hostile pattern cannot cost more than the caps allow.

const MAX_PATTERN_CHARS: usize = 256;
const MAX_NAME_CHARS: usize = 1024;

/// True when `name` matches the anchored glob `pattern` (a blank pattern matches nothing).
pub fn matches_glob(pattern: &str, name: &str) -> bool {
    todo!()
}

/// True when any of `patterns` matches `name`.
pub fn matches_any_glob<S: AsRef<str>>(patterns: &[S], name: &str) -> bool {
    patterns.iter().any(|pattern| matches_glob(pattern.as_ref(), name))
}
