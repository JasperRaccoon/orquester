//! Port of apps/daemon/src/shell-quote.ts

/// One POSIX single-quoted shell word: `'` becomes `'\''`. Safe for any value without NUL.
pub fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// One POSIX shell word, quoted only when it has to be.
pub fn shell_word(value: &str) -> String {
    if rt::re!(r"^[A-Za-z0-9_./:@%+=-]+$").test(value) { value.to_owned() } else { sh_quote(value) }
}
