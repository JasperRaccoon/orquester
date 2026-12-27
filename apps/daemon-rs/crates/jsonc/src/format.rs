//! Port of `jsonc-parser/lib/umd/impl/format.js` and `string-intern.js`.
use crate::scanner::{JSONScanner, ScanError, SyntaxKind};
use crate::text::{char_code_at, decode, encode, substring};
use crate::{Edit, EditResult, Range};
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
    /// Keep the line breaks as they are.
    pub keep_lines: bool,
}

/// The edits that format `range` of the text, or all of it; apply them with [`crate::apply_edits`].
pub fn format(document_text: &str, range: Option<Range>, options: &FormattingOptions) -> EditResult {
    let content = |content: Option<Vec<u16>>| content.map_or_else(|| "undefined".to_owned(), |units| decode(&units));
    format_units(&encode(document_text), range, options)
        .into_iter()
        .map(|edit| Edit { offset: edit.offset, length: edit.length, content: content(edit.content) })
        .collect()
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
    keep_lines: bool,
    range: Option<(i64, i64)>,
    scanner: JSONScanner<'a>,
    eol: Vec<u16>,
    indent_value: Vec<u16>,
    initial_indent_level: i64,
    indent_level: i64,
    number_line_breaks: i64,
    has_error: bool,
    edit_operations: Vec<UnitEdit>,
}

impl Formatter<'_> {
    fn new_lines_and_indent(&self) -> Option<Vec<u16>> {
        let level = self.initial_indent_level + self.indent_level;
        let with_indent = |mut text: Vec<u16>| {
            text.extend(repeat(&self.indent_value, level));
            Some(text)
        };
        if self.number_line_breaks > 1 {
            return with_indent(repeat(&self.eol, self.number_line_breaks));
        }
        let eol_fast_path_supported = matches!(self.eol.as_slice(), [0x0a] | [0x0d] | [0x0d, 0x0a]);
        if eol_fast_path_supported && self.indent_value.len() as i64 * level == CACHED_BREAK_LINES {
            return None;
        }
        with_indent(self.eol.clone())
    }

    fn scan_next(&mut self) -> SyntaxKind {
        let mut token = self.scanner.scan();
        self.number_line_breaks = 0;
        while matches!(token, SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia) {
            if token == SyntaxKind::LineBreakTrivia {
                self.number_line_breaks = if self.keep_lines { self.number_line_breaks + 1 } else { 1 };
            }
            token = self.scanner.scan();
        }
        self.has_error = token == SyntaxKind::Unknown || self.scanner.get_token_error() != ScanError::None;
        token
    }

    fn add_edit(&mut self, text: Option<Vec<u16>>, start_offset: i64, end_offset: i64) {
        if !self.has_error
            && self.range.is_none_or(|(start, end)| start_offset < end && end_offset > start)
            && text.as_deref() != Some(substring(self.document_text, start_offset, end_offset))
        {
            self.edit_operations.push(UnitEdit { offset: start_offset, length: end_offset - start_offset, content: text });
        }
    }
}

pub(crate) fn format_units(document_text: &[u16], range: Option<Range>, options: &FormattingOptions) -> Vec<UnitEdit> {
    let (format_text, format_text_start, initial_indent_level) = match range {
        Some(range) => {
            let mut start = range.offset;
            while start > 0 && !is_eol(document_text, start - 1) {
                start -= 1;
            }
            let mut end_offset = range.offset + range.length;
            while end_offset < document_text.len() as i64 && !is_eol(document_text, end_offset) {
                end_offset += 1;
            }
            let format_text = substring(document_text, start, end_offset);
            (format_text, start, compute_indent_level(format_text, options))
        }
        None => (document_text, 0, 0),
    };
    let indent_value = if options.insert_spaces { repeat(SPACE, tab_size(options)) } else { vec![0x09] };
    let mut f = Formatter {
        document_text,
        options,
        keep_lines: options.keep_lines,
        range: range.map(|r| (r.offset, r.offset + r.length)),
        scanner: JSONScanner::new(Cow::Borrowed(format_text), false),
        eol: get_eol(options, document_text),
        indent_value,
        initial_indent_level,
        indent_level: 0,
        number_line_breaks: 0,
        has_error: false,
        edit_operations: Vec::new(),
    };
    let keep_lines = options.keep_lines;
    let space = || Some(SPACE.to_vec());
    let empty = || Some(Vec::new());
    let is_comment = |token| matches!(token, SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia);

    let mut first_token = f.scan_next();
    if keep_lines && f.number_line_breaks > 0 {
        f.add_edit(Some(repeat(&f.eol, f.number_line_breaks)), 0, 0);
    }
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
        while f.number_line_breaks == 0 && is_comment(second_token) {
            let comment_token_start = f.scanner.get_token_offset() + format_text_start;
            f.add_edit(space(), first_token_end, comment_token_start);
            first_token_end = f.scanner.get_token_offset() + f.scanner.get_token_length() + format_text_start;
            needs_line_break = second_token == SyntaxKind::LineCommentTrivia;
            replace_content = if needs_line_break { f.new_lines_and_indent() } else { empty() };
            second_token = f.scan_next();
        }
        let kept_line = keep_lines && f.number_line_breaks > 0;
        let closes = match second_token {
            SyntaxKind::CloseBraceToken => Some(SyntaxKind::OpenBraceToken),
            SyntaxKind::CloseBracketToken => Some(SyntaxKind::OpenBracketToken),
            _ => None,
        };
        if let Some(open) = closes {
            if first_token != open {
                f.indent_level -= 1;
            }
            if kept_line || !keep_lines && first_token != open {
                replace_content = f.new_lines_and_indent();
            } else if keep_lines {
                replace_content = space();
            }
        } else {
            match first_token {
                SyntaxKind::OpenBracketToken | SyntaxKind::OpenBraceToken | SyntaxKind::CommaToken => {
                    if first_token != SyntaxKind::CommaToken {
                        f.indent_level += 1;
                    }
                    replace_content = if kept_line || !keep_lines { f.new_lines_and_indent() } else { space() };
                }
                SyntaxKind::LineCommentTrivia => replace_content = f.new_lines_and_indent(),
                SyntaxKind::BlockCommentTrivia => {
                    if f.number_line_breaks > 0 {
                        replace_content = f.new_lines_and_indent();
                    } else if !needs_line_break {
                        replace_content = space();
                    }
                }
                SyntaxKind::ColonToken => {
                    if kept_line {
                        replace_content = f.new_lines_and_indent();
                    } else if !needs_line_break {
                        replace_content = space();
                    }
                }
                SyntaxKind::StringLiteral => {
                    if kept_line {
                        replace_content = f.new_lines_and_indent();
                    } else if second_token == SyntaxKind::ColonToken && !needs_line_break {
                        replace_content = empty();
                    }
                }
                SyntaxKind::NullKeyword
                | SyntaxKind::TrueKeyword
                | SyntaxKind::FalseKeyword
                | SyntaxKind::NumericLiteral
                | SyntaxKind::CloseBraceToken
                | SyntaxKind::CloseBracketToken => {
                    if kept_line {
                        replace_content = f.new_lines_and_indent();
                    } else if is_comment(second_token) && !needs_line_break {
                        replace_content = space();
                    } else if second_token != SyntaxKind::CommaToken && second_token != SyntaxKind::EOF {
                        f.has_error = true;
                    }
                }
                SyntaxKind::Unknown => f.has_error = true,
                SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia | SyntaxKind::EOF => {}
            }
            if f.number_line_breaks > 0 && is_comment(second_token) {
                replace_content = f.new_lines_and_indent();
            }
        }
        if second_token == SyntaxKind::EOF {
            replace_content = if kept_line {
                f.new_lines_and_indent()
            } else if f.options.insert_final_newline {
                Some(f.eol.clone())
            } else {
                empty()
            };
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
