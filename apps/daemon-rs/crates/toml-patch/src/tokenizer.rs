//! Port of `tokenizer.ts` and `cursor.ts`: a lazy token stream with one token of lookahead.
use crate::location::{Location, find_position};
use crate::parse_error::err;
use rt_core::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenType {
    Bracket,
    Curly,
    Equal,
    Comma,
    Dot,
    Comment,
    Literal,
}

impl TokenType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bracket => "Bracket",
            Self::Curly => "Curly",
            Self::Equal => "Equal",
            Self::Comma => "Comma",
            Self::Dot => "Dot",
            Self::Comment => "Comment",
            Self::Literal => "Literal",
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Token {
    pub ty: TokenType,
    pub raw: String,
    pub loc: Location,
}

/// The first newline style seen, and whether a different one followed.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct NewlineScanState {
    /// `Some(true)` for CRLF.
    pub reference_crlf: Option<bool>,
    pub mixed: bool,
}

const TAB: u16 = 0x09;
const LF: u16 = 0x0a;
const CR: u16 = 0x0d;
const SPACE: u16 = 0x20;
const DQ: u16 = 0x22;
const SQ: u16 = 0x27;
const BACKSLASH: u16 = 0x5c;

fn is_control(c: u16) -> bool {
    c <= 0x1f || c == 0x7f
}

pub(crate) struct Tokenizer<'a> {
    input: &'a [u16],
    pos: usize,
    /// Line feeds passed so far.
    lines: Vec<usize>,
    pub newlines: NewlineScanState,
}

impl<'a> Tokenizer<'a> {
    pub fn new(input: &'a [u16]) -> Self {
        Self { input, pos: 0, lines: Vec::new(), newlines: NewlineScanState::default() }
    }
    fn at(&self, i: usize) -> Option<u16> {
        self.input.get(i).copied()
    }
    fn fail<T>(&self, index: usize, message: impl AsRef<str>) -> Result<T> {
        err(self.input, find_position(&self.lines, index), message)
    }
    fn token(&self, ty: TokenType, start: usize, end: usize) -> Token {
        Token {
            ty,
            raw: String::from_utf16_lossy(&self.input[start..end]),
            loc: Location { start: find_position(&self.lines, start), end: find_position(&self.lines, end) },
        }
    }

    pub fn next(&mut self) -> Result<Option<Token>> {
        while let Some(code) = self.at(self.pos) {
            if is_control(code) && !matches!(code, TAB | CR | LF) {
                return self.fail(self.pos, format!("Control char 0x{code:02X} not allowed"));
            }
            if code == CR && self.at(self.pos + 1) != Some(LF) {
                return self.fail(self.pos, "Standalone CR; must be CRLF or LF");
            }
            let single = match code {
                SPACE | TAB | CR => {
                    self.pos += 1;
                    continue;
                }
                LF => {
                    self.record_newline(self.pos);
                    self.pos += 1;
                    continue;
                }
                0x5b | 0x5d => Some(TokenType::Bracket),
                0x7b | 0x7d => Some(TokenType::Curly),
                0x3d => Some(TokenType::Equal),
                0x2c => Some(TokenType::Comma),
                0x2e => Some(TokenType::Dot),
                _ => None,
            };
            let token = if let Some(ty) = single {
                self.token(ty, self.pos, self.pos + 1)
            } else if code == 0x23 {
                self.comment()?
            } else if self.check_three(self.pos, SQ) {
                self.multiline(SQ)?
            } else if self.check_three(self.pos, DQ) {
                self.multiline(DQ)?
            } else {
                self.string()?
            };
            self.pos += 1;
            return Ok(Some(token));
        }
        Ok(None)
    }

    fn record_newline(&mut self, lf: usize) {
        self.lines.push(lf);
        let crlf = lf > 0 && self.at(lf - 1) == Some(CR);
        match self.newlines.reference_crlf {
            None => self.newlines.reference_crlf = Some(crlf),
            Some(reference) if reference != crlf => self.newlines.mixed = true,
            Some(_) => {}
        }
    }

    fn comment(&mut self) -> Result<Token> {
        let start = self.pos;
        while let Some(next) = self.at(self.pos + 1) {
            if next == LF || next == CR {
                break;
            }
            self.pos += 1;
            if is_control(next) && next != TAB {
                return self.fail(self.pos, format!("Control char 0x{next:02X} not allowed"));
            }
        }
        Ok(self.token(TokenType::Comment, start, self.pos + 1))
    }

    fn multiline(&mut self, quote: u16) -> Result<Token> {
        let start = self.pos;
        let quote_char = char::from(quote as u8);
        self.pos += 3;
        // Closes on the first unescaped triple; a run of 4 or 5 quotes keeps the first 1 or 2 as content.
        while let Some(cc) = self.at(self.pos) {
            if self.check_three(self.pos, quote) {
                let mut run = 3;
                while self.at(self.pos + run) == Some(quote) {
                    run += 1;
                }
                if run >= 6 {
                    return self.fail(
                        self.pos,
                        format!("Invalid multiline string: {run} consecutive {quote_char} characters"),
                    );
                }
                self.pos += run - 1;
                break;
            }
            if cc == CR && self.at(self.pos + 1) != Some(LF) {
                return self.fail(self.pos, "Standalone CR in multiline string; must be CRLF or LF");
            }
            if is_control(cc) && !matches!(cc, TAB | LF | CR) {
                let kind = if quote == DQ { "multiline basic strings" } else { "multiline literal strings" };
                let message = match cc {
                    0 => format!("Null (0x00) not allowed in {kind}"),
                    0x7f => format!("DEL (0x7F) not allowed in {kind}"),
                    _ => format!("Control char 0x{cc:02X} not allowed in {kind}"),
                };
                return self.fail(self.pos, message);
            }
            if cc == LF {
                self.record_newline(self.pos);
            }
            self.pos += 1;
        }
        if self.pos >= self.input.len() {
            let quotes = quote_char.to_string().repeat(3);
            let backslashes = self.input.iter().rev().take_while(|u| **u == BACKSLASH).count();
            let hint = if quote == DQ && backslashes % 2 != 0 { " (possible escape issue)" } else { "" };
            return self.fail(self.pos, format!("Unterminated multiline {quotes}{hint}"));
        }
        Ok(self.token(TokenType::Literal, start, self.pos + 1))
    }

    /// Keys, strings, numbers, booleans and dates.
    fn string(&mut self) -> Result<Token> {
        let start = self.pos;
        let ch = self.input[start];
        let leading = char::from_u32(ch.into())
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ',' | '"' | '\'' | '+' | '-'));
        if !leading {
            return self.fail(start, format!("Unexpected char \"{}\"", String::from_utf16_lossy(&[ch])));
        }
        let mut double_quoted = ch == DQ;
        let mut single_quoted = ch == SQ;
        while let Some(next) = self.at(self.pos + 1) {
            let quoted = double_quoted || single_quoted;
            if !quoted && matches!(next, SPACE | TAB | LF | CR | 0x2c | 0x2e | 0x5d | 0x7d | 0x3d | 0x23) {
                break;
            }
            self.pos += 1;
            if !quoted && is_control(next) {
                return self.fail(self.pos, format!("Control char 0x{next:02X} not allowed in unquoted value"));
            }
            if quoted && is_control(next) && next != TAB {
                let kind = if double_quoted { "basic strings" } else { "literal strings" };
                let name = match next {
                    LF => "Newline",
                    CR => "Carriage return",
                    0 => "Null",
                    0x7f => "DEL",
                    _ => "",
                };
                let message = if name.is_empty() {
                    format!("Control char 0x{next:02X} not allowed in {kind}")
                } else {
                    format!("{name} (0x{next:02X}) not allowed in {kind}")
                };
                return self.fail(self.pos, message);
            }
            if next == DQ && !single_quoted {
                double_quoted = !double_quoted;
            }
            if next == SQ && !double_quoted {
                single_quoted = !single_quoted;
            }
            if double_quoted && next == BACKSLASH && matches!(self.at(self.pos + 1), Some(DQ | BACKSLASH)) {
                self.pos += 1;
            }
        }
        if double_quoted || single_quoted {
            let quote = if double_quoted { '"' } else { '\'' };
            return self.fail(start, format!("Expected close of string with {quote}"));
        }
        Ok(self.token(TokenType::Literal, start, self.pos + 1))
    }

    /// Three `check` in a row from `current`, not escaped (a literal string has no escapes).
    fn check_three(&self, current: usize, check: u16) -> bool {
        if (0..3).any(|i| self.at(current + i) != Some(check)) {
            return false;
        }
        check == SQ || self.input[..current].iter().rev().take_while(|u| **u == BACKSLASH).count() % 2 == 0
    }
}

pub(crate) struct Cursor<'a> {
    pub tokens: Tokenizer<'a>,
    /// The current token, `None` before the start and past the end.
    pub value: Option<Token>,
    pub done: bool,
    peeked: Option<Option<Token>>,
}

impl<'a> Cursor<'a> {
    pub fn new(input: &'a [u16]) -> Self {
        Self { tokens: Tokenizer::new(input), value: None, done: false, peeked: None }
    }
    /// Moves on; `false` at the end.
    pub fn next(&mut self) -> Result<bool> {
        if self.done {
            return Ok(false);
        }
        self.value = match self.peeked.take() {
            Some(token) => token,
            None => self.tokens.next()?,
        };
        self.done = self.value.is_none();
        Ok(!self.done)
    }
    pub fn peek(&mut self) -> Result<Option<&Token>> {
        if self.done {
            return Ok(None);
        }
        if self.peeked.is_none() {
            self.peeked = Some(self.tokens.next()?);
        }
        Ok(self.peeked.as_ref().and_then(Option::as_ref))
    }
    pub fn peek_is(&mut self, ty: TokenType) -> Result<bool> {
        Ok(self.peek()?.is_some_and(|t| t.ty == ty))
    }
}
