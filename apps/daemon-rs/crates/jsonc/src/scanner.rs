//! Port of `jsonc-parser/lib/umd/impl/scanner.js`.
use crate::text::{char_code_at, decode, encode, substring};
use std::borrow::Cow;

/// The kind of a scanned token; `kind as i32` is the TS enum's number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum SyntaxKind {
    OpenBraceToken = 1,
    CloseBraceToken = 2,
    OpenBracketToken = 3,
    CloseBracketToken = 4,
    CommaToken = 5,
    ColonToken = 6,
    NullKeyword = 7,
    TrueKeyword = 8,
    FalseKeyword = 9,
    StringLiteral = 10,
    NumericLiteral = 11,
    LineCommentTrivia = 12,
    BlockCommentTrivia = 13,
    LineBreakTrivia = 14,
    Trivia = 15,
    Unknown = 16,
    EOF = 17,
}

/// What was wrong with the last scanned token; `error as i32` is the TS enum's number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ScanError {
    None = 0,
    UnexpectedEndOfComment = 1,
    UnexpectedEndOfString = 2,
    UnexpectedEndOfNumber = 3,
    InvalidUnicode = 4,
    InvalidEscapeCharacter = 5,
    InvalidCharacter = 6,
}

/// Creates a scanner on `text`; with `ignore_trivia`, whitespace, line breaks and comments are skipped.
pub fn create_scanner(text: &str, ignore_trivia: bool) -> JSONScanner<'static> {
    JSONScanner::new(Cow::Owned(encode(text)), ignore_trivia)
}

/// The token reader behind every function here; made by [`create_scanner`].
pub struct JSONScanner<'a> {
    text: Cow<'a, [u16]>,
    ignore_trivia: bool,
    len: i64,
    pos: i64,
    value: Vec<u16>,
    token_offset: i64,
    token: SyntaxKind,
    line_number: i64,
    line_start_offset: i64,
    token_line_start_offset: i64,
    prev_token_line_start_offset: i64,
    scan_error: ScanError,
}

const LF: u16 = 0x0a;
const CR: u16 = 0x0d;

impl<'a> JSONScanner<'a> {
    pub(crate) fn new(text: Cow<'a, [u16]>, ignore_trivia: bool) -> Self {
        let len = text.len() as i64;
        Self {
            text,
            ignore_trivia,
            len,
            pos: 0,
            value: Vec::new(),
            token_offset: 0,
            token: SyntaxKind::Unknown,
            line_number: 0,
            line_start_offset: 0,
            token_line_start_offset: 0,
            prev_token_line_start_offset: 0,
            scan_error: ScanError::None,
        }
    }

    /// Moves to `pos`; the line counters keep their values.
    pub fn set_position(&mut self, pos: i64) {
        self.pos = pos;
        self.value.clear();
        self.token_offset = 0;
        self.token = SyntaxKind::Unknown;
        self.scan_error = ScanError::None;
    }
    /// The offset after the last read token; one past the end of the text after an unclosed block comment.
    pub fn get_position(&self) -> i64 {
        self.pos
    }
    /// Reads the next token.
    pub fn scan(&mut self) -> SyntaxKind {
        loop {
            let result = self.scan_next();
            if !(self.ignore_trivia && (SyntaxKind::LineCommentTrivia as i32..=SyntaxKind::Trivia as i32).contains(&(result as i32))) {
                return result;
            }
        }
    }
    /// The last read token.
    pub fn get_token(&self) -> SyntaxKind {
        self.token
    }
    /// The last read token's value: a string without quotes and unescaped; a comment with the character before it, if any.
    pub fn get_token_value(&self) -> String {
        decode(&self.value)
    }
    pub(crate) fn token_value_units(&self) -> &[u16] {
        &self.value
    }
    /// Where the last read token starts.
    pub fn get_token_offset(&self) -> i64 {
        self.token_offset
    }
    /// The last read token's length.
    pub fn get_token_length(&self) -> i64 {
        self.pos - self.token_offset
    }
    /// The zero-based line the last read token starts on.
    pub fn get_token_start_line(&self) -> i64 {
        self.line_start_offset
    }
    /// The zero-based column the last read token starts at.
    pub fn get_token_start_character(&self) -> i64 {
        self.token_offset - self.prev_token_line_start_offset
    }
    /// The error of the last scan.
    pub fn get_token_error(&self) -> ScanError {
        self.scan_error
    }

    fn code(&self, pos: i64) -> Option<u16> {
        char_code_at(&self.text, pos)
    }
    fn digit_at(&self, pos: i64) -> bool {
        self.code(pos).is_some_and(is_digit)
    }
    fn is(&self, pos: i64, ch: char) -> bool {
        self.code(pos) == Some(ch as u16)
    }

    /// Exactly four hex digits; on fewer, the position stays after the ones read.
    fn scan_hex_digits(&mut self) -> Option<u16> {
        let mut value = 0u16;
        for _ in 0..4 {
            let digit = self.code(self.pos).and_then(|c| char::from_u32(c.into())).and_then(|c| c.to_digit(16))?;
            value = value << 4 | digit as u16;
            self.pos += 1;
        }
        Some(value)
    }

    fn skip_digits(&mut self) {
        while self.digit_at(self.pos) {
            self.pos += 1;
        }
    }

    fn scan_number(&mut self) {
        let start = self.pos;
        let zero = self.is(self.pos, '0');
        self.pos += 1;
        if !zero {
            self.skip_digits();
        }
        if self.is(self.pos, '.') {
            self.pos += 1;
            if !self.digit_at(self.pos) {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
                self.value.extend_from_slice(substring(&self.text, start, self.pos));
                return;
            }
            self.skip_digits();
        }
        let mut end = self.pos;
        if self.is(self.pos, 'E') || self.is(self.pos, 'e') {
            self.pos += 1;
            if self.is(self.pos, '+') || self.is(self.pos, '-') {
                self.pos += 1;
            }
            if self.digit_at(self.pos) {
                self.skip_digits();
                end = self.pos;
            } else {
                self.scan_error = ScanError::UnexpectedEndOfNumber;
            }
        }
        self.value.extend_from_slice(substring(&self.text, start, end));
    }

    fn scan_string(&mut self) {
        let mut start = self.pos;
        loop {
            let Some(ch) = self.code(self.pos) else {
                self.value.extend_from_slice(substring(&self.text, start, self.pos));
                self.scan_error = ScanError::UnexpectedEndOfString;
                return;
            };
            if ch == '"' as u16 {
                self.value.extend_from_slice(substring(&self.text, start, self.pos));
                self.pos += 1;
                return;
            }
            if ch == '\\' as u16 {
                self.value.extend_from_slice(substring(&self.text, start, self.pos));
                self.pos += 1;
                let Some(ch2) = self.code(self.pos) else {
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    return;
                };
                self.pos += 1;
                match char::from_u32(ch2.into()) {
                    Some(c @ ('"' | '\\' | '/')) => self.value.push(c as u16),
                    Some('b') => self.value.push(0x08),
                    Some('f') => self.value.push(0x0c),
                    Some('n') => self.value.push(LF),
                    Some('r') => self.value.push(CR),
                    Some('t') => self.value.push(0x09),
                    Some('u') => match self.scan_hex_digits() {
                        Some(ch3) => self.value.push(ch3),
                        None => self.scan_error = ScanError::InvalidUnicode,
                    },
                    _ => self.scan_error = ScanError::InvalidEscapeCharacter,
                }
                start = self.pos;
                continue;
            }
            if ch <= 0x1f {
                if is_line_break(ch) {
                    self.value.extend_from_slice(substring(&self.text, start, self.pos));
                    self.scan_error = ScanError::UnexpectedEndOfString;
                    return;
                }
                // An error, but the string goes on.
                self.scan_error = ScanError::InvalidCharacter;
            }
            self.pos += 1;
        }
    }

    fn scan_next(&mut self) -> SyntaxKind {
        self.value.clear();
        self.scan_error = ScanError::None;
        self.token_offset = self.pos;
        self.line_start_offset = self.line_number;
        self.prev_token_line_start_offset = self.token_line_start_offset;
        self.token = self.read_token();
        self.token
    }

    fn read_token(&mut self) -> SyntaxKind {
        if self.pos >= self.len {
            self.token_offset = self.len;
            return SyntaxKind::EOF;
        }
        // Only a caller's negative `set_position` has no unit here; JS reads `NaN`, which is an unknown symbol.
        let code = self.code(self.pos).unwrap_or(0);
        if is_white_space(code) {
            while let Some(c) = self.code(self.pos).filter(|c| is_white_space(*c)) {
                self.value.push(c);
                self.pos += 1;
            }
            return SyntaxKind::Trivia;
        }
        if is_line_break(code) {
            self.pos += 1;
            self.value.push(code);
            if code == CR && self.code(self.pos) == Some(LF) {
                self.pos += 1;
                self.value.push(LF);
            }
            self.line_number += 1;
            self.token_line_start_offset = self.pos;
            return SyntaxKind::LineBreakTrivia;
        }
        let punctuation = match char::from_u32(code.into()) {
            Some('{') => SyntaxKind::OpenBraceToken,
            Some('}') => SyntaxKind::CloseBraceToken,
            Some('[') => SyntaxKind::OpenBracketToken,
            Some(']') => SyntaxKind::CloseBracketToken,
            Some(':') => SyntaxKind::ColonToken,
            Some(',') => SyntaxKind::CommaToken,
            Some('"') => {
                self.pos += 1;
                self.scan_string();
                return SyntaxKind::StringLiteral;
            }
            Some('/') => return self.read_comment(code),
            Some('-') => {
                self.value.push(code);
                self.pos += 1;
                if !self.digit_at(self.pos) {
                    return SyntaxKind::Unknown;
                }
                self.scan_number();
                return SyntaxKind::NumericLiteral;
            }
            Some('0'..='9') => {
                self.scan_number();
                return SyntaxKind::NumericLiteral;
            }
            _ => return self.read_word(),
        };
        self.pos += 1;
        punctuation
    }

    fn read_comment(&mut self, code: u16) -> SyntaxKind {
        // One character early, as in the original: a comment's value starts with the character before it.
        let start = self.pos - 1;
        if self.is(self.pos + 1, '/') {
            self.pos += 2;
            while self.pos < self.len && !self.code(self.pos).is_some_and(is_line_break) {
                self.pos += 1;
            }
            self.value.extend_from_slice(substring(&self.text, start, self.pos));
            return SyntaxKind::LineCommentTrivia;
        }
        if self.is(self.pos + 1, '*') {
            self.pos += 2;
            let safe_length = self.len - 1; // For lookahead.
            let mut comment_closed = false;
            while self.pos < safe_length {
                let ch = self.code(self.pos);
                if ch == Some('*' as u16) && self.is(self.pos + 1, '/') {
                    self.pos += 2;
                    comment_closed = true;
                    break;
                }
                self.pos += 1;
                if ch.is_some_and(is_line_break) {
                    if ch == Some(CR) && self.code(self.pos) == Some(LF) {
                        self.pos += 1;
                    }
                    self.line_number += 1;
                    self.token_line_start_offset = self.pos;
                }
            }
            if !comment_closed {
                self.pos += 1;
                self.scan_error = ScanError::UnexpectedEndOfComment;
            }
            self.value.extend_from_slice(substring(&self.text, start, self.pos));
            return SyntaxKind::BlockCommentTrivia;
        }
        self.value.push(code);
        self.pos += 1;
        SyntaxKind::Unknown
    }

    /// A keyword, or everything up to the next punctuation or blank as one unknown token.
    fn read_word(&mut self) -> SyntaxKind {
        while self.pos < self.len && self.code(self.pos).is_none_or(is_unknown_content_character) {
            self.pos += 1;
        }
        self.value.extend_from_slice(substring(&self.text, self.token_offset, self.pos));
        let is_word = |word: &str| self.value.iter().copied().eq(word.encode_utf16());
        if is_word("true") {
            SyntaxKind::TrueKeyword
        } else if is_word("false") {
            SyntaxKind::FalseKeyword
        } else if is_word("null") {
            SyntaxKind::NullKeyword
        } else {
            SyntaxKind::Unknown
        }
    }
}

fn is_unknown_content_character(code: u16) -> bool {
    if is_white_space(code) || is_line_break(code) {
        return false;
    }
    !matches!(char::from_u32(code.into()), Some('}' | ']' | '{' | '[' | '"' | ':' | ',' | '/'))
}

fn is_white_space(ch: u16) -> bool {
    ch == 0x20 || ch == 0x09
}

fn is_line_break(ch: u16) -> bool {
    ch == LF || ch == CR
}

fn is_digit(ch: u16) -> bool {
    (0x30..=0x39).contains(&ch)
}
