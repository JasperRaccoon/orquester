//! Port of `jsonc-parser/lib/umd/impl/format.js` and `string-intern.js`.
use crate::scanner::{JSONScanner, ScanError, SyntaxKind};
use crate::text::{char_code_at, encode, substring};
use std::borrow::Cow;

/// How to lay the text out; usable in a `const` (`eol: Some(Cow::Borrowed("\n"))`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FormattingOptions {
    /// Spaces per indent with `insert_spaces`; absent or 0 is 4.
    pub tab_size: Option<i64>,
    /// Indent with spaces; otherwise with one tab.
    pub insert_spaces: bool,
    /// The line break for a text that has none; the first one in the text wins. Absent is `"\n"`.
    pub eol: Option<Cow<'static, str>>,
    /// End the text with a line break.
    pub insert_final_newline: bool,
}

/// An edit on UTF-16 text. `content` is `None` where the original's is `undefined`: see `CACHED_BREAK_LINES`.
pub(crate) struct UnitEdit {
    pub offset: i64,
    pub length: i64,
    pub content: Option<Vec<u16>>,
}

/// The original caches line breaks with up to 199 characters of indent, but looks 200 up in the cache too and gets `undefined`.
const CACHED_BREAK_LINES: i64 = 200;

const SPACE: &[u16] = &[0x20];

struct Formatter<'a> {
    document_text: &'a [u16],
    options: &'a FormattingOptions,
    range: (i64, i64),
    scanner: JSONScanner<'a>,
    eol: Vec<u16>,
    indent_value: Vec<u16>,
    initial_indent_level: i64,
    indent_level: i64,
    /// Whether a line break came before the last token.
    line_break: bool,
    has_error: bool,
    edit_operations: Vec<UnitEdit>,
}

impl Formatter<'_> {
    fn new_lines_and_indent(&self) -> Option<Vec<u16>> {
        let level = self.initial_indent_level + self.indent_level;
        let eol_fast_path_supported = matches!(self.eol.as_slice(), [0x0a] | [0x0d] | [0x0d, 0x0a]);
        if eol_fast_path_supported && self.indent_value.len() as i64 * level == CACHED_BREAK_LINES {
            return None;
        }
        let mut text = self.eol.clone();
        text.extend(repeat(&self.indent_value, level));
        Some(text)
    }

    fn scan_next(&mut self) -> SyntaxKind {
        let mut token = self.scanner.scan();
        self.line_break = false;
        while matches!(token, SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia) {
            self.line_break |= token == SyntaxKind::LineBreakTrivia;
            token = self.scanner.scan();
        }
        self.has_error = token == SyntaxKind::Unknown || self.scanner.get_token_error() != ScanError::None;
        token
    }

    fn add_edit(&mut self, text: Option<Vec<u16>>, start_offset: i64, end_offset: i64) {
        let (start, end) = self.range;
        if !self.has_error
            && start_offset < end
            && end_offset > start
            && text.as_deref() != Some(substring(self.document_text, start_offset, end_offset))
        {
            self.edit_operations.push(UnitEdit { offset: start_offset, length: end_offset - start_offset, content: text });
        }
    }
}

/// The edits that format the lines of `range` (start, end).
pub(crate) fn format_units(document_text: &[u16], range: (i64, i64), options: &FormattingOptions) -> Vec<UnitEdit> {
    let (mut format_text_start, mut end_offset) = range;
    while format_text_start > 0 && !is_eol(document_text, format_text_start - 1) {
        format_text_start -= 1;
    }
    while end_offset < document_text.len() as i64 && !is_eol(document_text, end_offset) {
        end_offset += 1;
    }
    let format_text = substring(document_text, format_text_start, end_offset);
    let initial_indent_level = compute_indent_level(format_text, options);
    let indent_value = if options.insert_spaces { repeat(SPACE, tab_size(options)) } else { vec![0x09] };
    let mut f = Formatter {
        document_text,
        options,
        range,
        scanner: JSONScanner::new(format_text),
        eol: get_eol(options, document_text),
        indent_value,
        initial_indent_level,
        indent_level: 0,
        line_break: false,
        has_error: false,
        edit_operations: Vec::new(),
    };
    let space = || Some(SPACE.to_vec());
    let empty = || Some(Vec::new());
    let is_comment = |token| matches!(token, SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia);

    let mut first_token = f.scan_next();
    if first_token != SyntaxKind::EOF {
        let first_token_start = f.scanner.get_token_offset() + format_text_start;
        let initial_indent = repeat(&f.indent_value, initial_indent_level);
        f.add_edit(Some(initial_indent), format_text_start, first_token_start);
    }
    while first_token != SyntaxKind::EOF {
        let mut first_token_end = f.scanner.get_token_offset() + f.scanner.get_token_length() + format_text_start;
        let mut second_token = f.scan_next();
        let mut replace_content = empty();
        let mut needs_line_break = false;
        while !f.line_break && is_comment(second_token) {
            let comment_token_start = f.scanner.get_token_offset() + format_text_start;
            f.add_edit(space(), first_token_end, comment_token_start);
            first_token_end = f.scanner.get_token_offset() + f.scanner.get_token_length() + format_text_start;
            needs_line_break = second_token == SyntaxKind::LineCommentTrivia;
            replace_content = if needs_line_break { f.new_lines_and_indent() } else { empty() };
            second_token = f.scan_next();
        }
        let closes = match second_token {
            SyntaxKind::CloseBraceToken => Some(SyntaxKind::OpenBraceToken),
            SyntaxKind::CloseBracketToken => Some(SyntaxKind::OpenBracketToken),
            _ => None,
        };
        if let Some(open) = closes {
            if first_token != open {
                f.indent_level -= 1;
                replace_content = f.new_lines_and_indent();
            }
        } else {
            match first_token {
                SyntaxKind::OpenBracketToken | SyntaxKind::OpenBraceToken | SyntaxKind::CommaToken => {
                    if first_token != SyntaxKind::CommaToken {
                        f.indent_level += 1;
                    }
                    replace_content = f.new_lines_and_indent();
                }
                SyntaxKind::LineCommentTrivia => replace_content = f.new_lines_and_indent(),
                SyntaxKind::BlockCommentTrivia => {
                    if f.line_break {
                        replace_content = f.new_lines_and_indent();
                    } else if !needs_line_break {
                        replace_content = space();
                    }
                }
                SyntaxKind::ColonToken => {
                    if !needs_line_break {
                        replace_content = space();
                    }
                }
                SyntaxKind::NullKeyword
                | SyntaxKind::TrueKeyword
                | SyntaxKind::FalseKeyword
                | SyntaxKind::NumericLiteral
                | SyntaxKind::CloseBraceToken
                | SyntaxKind::CloseBracketToken => {
                    if is_comment(second_token) && !needs_line_break {
                        replace_content = space();
                    } else if second_token != SyntaxKind::CommaToken && second_token != SyntaxKind::EOF {
                        f.has_error = true;
                    }
                }
                SyntaxKind::Unknown => f.has_error = true,
                SyntaxKind::StringLiteral | SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia | SyntaxKind::EOF => {}
            }
            if f.line_break && is_comment(second_token) {
                replace_content = f.new_lines_and_indent();
            }
        }
        if second_token == SyntaxKind::EOF {
            replace_content = if f.options.insert_final_newline { Some(f.eol.clone()) } else { empty() };
        }
        let second_token_start = f.scanner.get_token_offset() + format_text_start;
        f.add_edit(replace_content, first_token_end, second_token_start);
        first_token = second_token;
    }
    f.edit_operations
}

/// A count below 1 repeats nothing.
fn repeat(s: &[u16], count: i64) -> Vec<u16> {
    s.repeat(usize::try_from(count).unwrap_or(0))
}

fn tab_size(options: &FormattingOptions) -> i64 {
    options.tab_size.filter(|size| *size != 0).unwrap_or(4)
}

fn compute_indent_level(content: &[u16], options: &FormattingOptions) -> i64 {
    let tab_size = tab_size(options);
    let mut n_chars = 0;
    for ch in content {
        match ch {
            0x20 => n_chars += 1,
            0x09 => n_chars += tab_size,
            _ => break,
        }
    }
    (n_chars as f64 / tab_size as f64).floor() as i64
}

fn get_eol(options: &FormattingOptions, text: &[u16]) -> Vec<u16> {
    match text.iter().position(|ch| *ch == 0x0a || *ch == 0x0d) {
        Some(i) if text[i] == 0x0d && text.get(i + 1) == Some(&0x0a) => vec![0x0d, 0x0a],
        Some(i) => vec![text[i]],
        None => encode(options.eol.as_deref().filter(|eol| !eol.is_empty()).unwrap_or("\n")),
    }
}

/// Also `true` outside the text, as in the original (`"\r\n".indexOf("")` is 0).
pub(crate) fn is_eol(text: &[u16], offset: i64) -> bool {
    char_code_at(text, offset).is_none_or(|ch| ch == 0x0a || ch == 0x0d)
}
