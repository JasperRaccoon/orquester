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
use rt::str16;

const MAX_PATTERN_CHARS: usize = 256;
const MAX_NAME_CHARS: usize = 1024;

enum Token {
    Star,
    DoubleStar,
    Any,
    Char(char),
}

fn tokenize(pattern: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        tokens.push(match ch {
            '*' if chars.peek() == Some(&'*') => {
                while chars.next_if_eq(&'*').is_some() {}
                Token::DoubleStar
            }
            '*' => Token::Star,
            '?' => Token::Any,
            ch => Token::Char(ch),
        });
    }
    tokens
}

/// True when `name` matches the anchored glob `pattern` (a blank pattern matches nothing).
pub fn matches_glob(pattern: &str, name: &str) -> bool {
    let trimmed = str16::trim(pattern);
    if trimmed.is_empty() || str16::len(trimmed) > MAX_PATTERN_CHARS || str16::len(name) > MAX_NAME_CHARS {
        return false;
    }
    if !trimmed.contains(['*', '?']) {
        return trimmed == name;
    }
    // matched[0]: the tokens so far match the empty string; matched[j + 1]: they match the name up to and with its char `j`.
    let mut matched = vec![false; name.chars().count() + 1];
    matched[0] = true;
    for token in tokenize(trimmed) {
        // `up` is `prev[j - 1]`, `left` is `next[j - 1]`.
        let mut up = matched[0];
        let mut left = up && matches!(token, Token::Star | Token::DoubleStar);
        matched[0] = left;
        for (cell, ch) in matched[1..].iter_mut().zip(name.chars()) {
            let here = *cell;
            left = match token {
                Token::DoubleStar => here || left,
                Token::Star => here || (ch != '/' && left),
                Token::Any => up && ch != '/',
                Token::Char(wanted) => up && ch == wanted,
            };
            up = here;
            *cell = left;
        }
    }
    matched.last().copied().unwrap_or(false)
}

/// True when any of `patterns` matches `name`.
pub fn matches_any_glob<S: AsRef<str>>(patterns: &[S], name: &str) -> bool {
    patterns.iter().any(|pattern| matches_glob(pattern.as_ref(), name))
}
