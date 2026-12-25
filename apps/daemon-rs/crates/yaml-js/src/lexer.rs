//! Splits the source into lexical tokens. Besides slices of the source it emits three control tokens.
use crate::js::{NL, SP, TAB, UNDEF, at, index_of, starts_with, substring};

/// A document starts with the next token.
pub const DOCUMENT: &[u16] = &[0x02];
/// Unexpected end of flow mode.
pub const FLOW_END: &[u16] = &[0x18];
/// The next token is a scalar value.
pub const SCALAR: &[u16] = &[0x1f];

fn is_empty(ch: char) -> bool {
    matches!(ch, UNDEF | ' ' | '\n' | '\r' | '\t')
}
fn is_flow_indicator(ch: char) -> bool {
    matches!(ch, ',' | '[' | ']' | '{' | '}')
}
fn is_not_anchor_char(ch: char) -> bool {
    is_empty(ch) || is_flow_indicator(ch)
}
fn is_tag_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || (ch.is_ascii() && "-#;/?:@&=+$_.!~*'()".contains(ch))
}

#[derive(Clone, Copy)]
enum State {
    Stream,
    BlockStart,
    Doc,
    Flow,
}

struct Lexer<'a> {
    buf: &'a [u16],
    /// The explicit indent of a block scalar header less one, or -1.
    block_scalar_indent: i64,
    block_scalar_keep: bool,
    /// Whether a `:` can directly follow this node in a flow context.
    flow_key: bool,
    flow_level: usize,
    /// The indentation the next lines need to be part of the current scalar.
    indent_next: i64,
    indent_value: i64,
    /// The next `\n` (-1: none), when known.
    line_end_pos: Option<i64>,
    pos: i64,
    out: Vec<&'a [u16]>,
}

/// The lexical tokens of a complete source.
pub fn lex(source: &[u16]) -> Vec<&[u16]> {
    let mut lexer = Lexer {
        buf: source,
        block_scalar_indent: -1,
        block_scalar_keep: false,
        flow_key: false,
        flow_level: 0,
        indent_next: 0,
        indent_value: 0,
        line_end_pos: None,
        pos: 0,
        out: Vec::new(),
    };
    let mut next = State::Stream;
    while lexer.pos < source.len() as i64 {
        next = match next {
            State::Stream => lexer.parse_stream(),
            State::BlockStart => lexer.parse_block_start(),
            State::Doc => lexer.parse_document(),
            State::Flow => lexer.parse_flow_collection(),
        };
    }
    lexer.out
}

impl<'a> Lexer<'a> {
    fn ch(&self, i: i64) -> char {
        at(self.buf, i)
    }
    fn char_at(&self, n: i64) -> char {
        self.ch(self.pos + n)
    }
    fn at_line_end(&self) -> bool {
        let mut i = self.pos;
        while matches!(self.ch(i), ' ' | '\t') {
            i += 1;
        }
        match self.ch(i) {
            UNDEF | '#' | '\n' => true,
            '\r' => self.ch(i + 1) == '\n',
            _ => false,
        }
    }
    fn continue_scalar(&self, offset: i64) -> i64 {
        let mut ch = self.ch(offset);
        if self.indent_next > 0 {
            let mut indent = 0;
            while ch == ' ' {
                indent += 1;
                ch = self.ch(indent + offset);
            }
            if ch == '\r' && self.ch(indent + offset + 1) == '\n' {
                return offset + indent + 1;
            }
            return if ch == '\n' || indent >= self.indent_next { offset + indent } else { -1 };
        }
        if ch == '-' || ch == '.' {
            let rest = substring(self.buf, offset, offset + 3);
            if (starts_with(rest, "---") || starts_with(rest, "...")) && is_empty(self.ch(offset + 3)) {
                return -1;
            }
        }
        offset
    }
    fn get_line(&mut self) -> &'a [u16] {
        let mut end = match self.line_end_pos {
            Some(end) if end == -1 || end >= self.pos => end,
            _ => {
                let end = index_of(self.buf, NL, self.pos);
                self.line_end_pos = Some(end);
                end
            }
        };
        if end == -1 {
            return substring(self.buf, self.pos, i64::MAX);
        }
        if self.ch(end - 1) == '\r' {
            end -= 1;
        }
        substring(self.buf, self.pos, end)
    }

    fn parse_stream(&mut self) -> State {
        let mut line = self.get_line();
        if at(line, 0) == '\u{feff}' {
            self.push_count(1);
            line = &line[1..];
        }
        let len = line.len() as i64;
        if at(line, 0) == '%' {
            let mut dir_end = len;
            let mut cs = index_of(line, b'#'.into(), 0);
            while cs != -1 {
                if matches!(at(line, cs - 1), ' ' | '\t') {
                    dir_end = cs - 1;
                    break;
                }
                cs = index_of(line, b'#'.into(), cs + 1);
            }
            while matches!(at(line, dir_end - 1), ' ' | '\t') {
                dir_end -= 1;
            }
            let n = self.push_count(dir_end) + self.push_spaces(true);
            self.push_count(len - n); // possible comment
            return State::Stream;
        }
        if self.at_line_end() {
            let sp = self.push_spaces(true);
            self.push_count(len - sp);
            self.push_newline();
            return State::Stream;
        }
        self.out.push(DOCUMENT);
        self.parse_line_start()
    }
    fn parse_line_start(&mut self) -> State {
        let ch = self.char_at(0);
        if ch == '-' || ch == '.' {
            let s = substring(self.buf, self.pos, self.pos + 3);
            let start = starts_with(s, "---");
            if (start || starts_with(s, "...")) && is_empty(self.char_at(3)) {
                self.push_count(3);
                self.indent_value = 0;
                self.indent_next = 0;
                return if start { State::Doc } else { State::Stream };
            }
        }
        self.indent_value = self.push_spaces(false);
        if self.indent_next > self.indent_value && !is_empty(self.char_at(1)) {
            self.indent_next = self.indent_value;
        }
        self.parse_block_start()
    }
    fn parse_block_start(&mut self) -> State {
        if matches!(self.char_at(0), '-' | '?' | ':') && is_empty(self.char_at(1)) {
            let n = self.push_count(1) + self.push_spaces(true);
            self.indent_next = self.indent_value + 1;
            self.indent_value += n;
            return State::BlockStart;
        }
        State::Doc
    }
    fn parse_document(&mut self) -> State {
        self.push_spaces(true);
        let line = self.get_line();
        let len = line.len() as i64;
        let mut n = self.push_indicators();
        match at(line, n) {
            ch @ ('#' | UNDEF) => {
                if ch == '#' {
                    self.push_count(len - n);
                }
                self.push_newline();
                self.parse_line_start()
            }
            '{' | '[' => {
                self.push_count(1);
                self.flow_key = false;
                self.flow_level = 1;
                State::Flow
            }
            '}' | ']' => {
                // this is an error
                self.push_count(1);
                State::Doc
            }
            '*' => {
                self.push_until(is_not_anchor_char);
                State::Doc
            }
            '"' | '\'' => self.parse_quoted_scalar(),
            '|' | '>' => {
                n += self.parse_block_scalar_header();
                n += self.push_spaces(true);
                self.push_count(len - n);
                self.push_newline();
                self.parse_block_scalar()
            }
            _ => self.parse_plain_scalar(),
        }
    }
    fn parse_flow_collection(&mut self) -> State {
        let mut indent = -1;
        loop {
            let nl = self.push_newline();
            let mut sp = 0;
            if nl > 0 {
                sp = self.push_spaces(false);
                indent = sp;
                self.indent_value = sp;
            }
            sp += self.push_spaces(true);
            if nl + sp <= 0 {
                break;
            }
        }
        let line = self.get_line();
        let first = at(line, 0);
        if (indent != -1 && indent < self.indent_next && first != '#')
            || (indent == 0 && (starts_with(line, "---") || starts_with(line, "...")) && is_empty(at(line, 3)))
        {
            // Allowing for the terminal ] or } at the same (rather than greater) indent level as the initial [ or {
            // is technically invalid, but failing here would be surprising to users.
            let at_flow_end_marker = indent == self.indent_next - 1 && self.flow_level == 1 && matches!(first, ']' | '}');
            if !at_flow_end_marker {
                // this is an error
                self.flow_level = 0;
                self.out.push(FLOW_END);
                return self.parse_line_start();
            }
        }
        let mut n = 0;
        while at(line, n) == ',' {
            n += self.push_count(1);
            n += self.push_spaces(true);
            self.flow_key = false;
        }
        n += self.push_indicators();
        match at(line, n) {
            UNDEF => State::Flow,
            '#' => {
                self.push_count(line.len() as i64 - n);
                State::Flow
            }
            '{' | '[' => {
                self.push_count(1);
                self.flow_key = false;
                self.flow_level += 1;
                State::Flow
            }
            '}' | ']' => {
                self.push_count(1);
                self.flow_key = true;
                self.flow_level = self.flow_level.saturating_sub(1);
                if self.flow_level > 0 { State::Flow } else { State::Doc }
            }
            '*' => {
                self.push_until(is_not_anchor_char);
                State::Flow
            }
            '"' | '\'' => {
                self.flow_key = true;
                self.parse_quoted_scalar()
            }
            ':' if self.flow_key || is_empty(self.char_at(1)) || self.char_at(1) == ',' => {
                self.flow_key = false;
                self.push_count(1);
                self.push_spaces(true);
                State::Flow
            }
            _ => {
                self.flow_key = false;
                self.parse_plain_scalar()
            }
        }
    }
    fn parse_quoted_scalar(&mut self) -> State {
        let quote = self.char_at(0) as u16;
        let mut end = index_of(self.buf, quote, self.pos + 1);
        if quote == u16::from(b'\'') {
            while end != -1 && self.ch(end + 1) == '\'' {
                end = index_of(self.buf, quote, end + 2);
            }
        } else {
            while end != -1 {
                let mut n = 0;
                while self.ch(end - 1 - n) == '\\' {
                    n += 1;
                }
                if n % 2 == 0 {
                    break;
                }
                end = index_of(self.buf, quote, end + 1);
            }
        }
        // Only looking for newlines within the quotes
        let qb = substring(self.buf, 0, end);
        let mut nl = index_of(qb, NL, self.pos);
        if nl != -1 {
            while nl != -1 {
                let cs = self.continue_scalar(nl + 1);
                if cs == -1 {
                    break;
                }
                nl = index_of(qb, NL, cs);
            }
            if nl != -1 {
                // this is an error caused by an unexpected unindent
                end = nl - if at(qb, nl - 1) == '\r' { 2 } else { 1 };
            }
        }
        if end == -1 {
            end = self.buf.len() as i64;
        }
        self.push_to_index(end + 1, false);
        if self.flow_level > 0 { State::Flow } else { State::Doc }
    }
    fn parse_block_scalar_header(&mut self) -> i64 {
        self.block_scalar_indent = -1;
        self.block_scalar_keep = false;
        let mut i = self.pos;
        loop {
            i += 1;
            match self.ch(i) {
                '+' => self.block_scalar_keep = true,
                c @ '1'..='9' => self.block_scalar_indent = c as i64 - '1' as i64,
                '-' => {}
                _ => break,
            }
        }
        self.push_until(|ch| is_empty(ch) || ch == '#')
    }
    fn parse_block_scalar(&mut self) -> State {
        let mut nl = self.pos - 1; // may be -1 if self.pos == 0
        let mut indent = 0;
        let mut i = self.pos;
        loop {
            match self.ch(i) {
                ' ' => indent += 1,
                '\n' => {
                    nl = i;
                    indent = 0;
                }
                '\r' if self.ch(i + 1) == '\n' => {}
                _ => break,
            }
            i += 1;
        }
        if indent >= self.indent_next {
            if self.block_scalar_indent == -1 {
                self.indent_next = indent;
            } else {
                self.indent_next = self.block_scalar_indent + if self.indent_next == 0 { 1 } else { self.indent_next };
            }
            loop {
                let cs = self.continue_scalar(nl + 1);
                if cs == -1 {
                    break;
                }
                nl = index_of(self.buf, NL, cs);
                if nl == -1 {
                    break;
                }
            }
            if nl == -1 {
                nl = self.buf.len() as i64;
            }
        }
        // Trailing insufficiently indented tabs are invalid.
        // To catch that during parsing, we include them in the block scalar value.
        let mut i = nl + 1;
        while self.ch(i) == ' ' {
            i += 1;
        }
        if self.ch(i) == '\t' {
            while matches!(self.ch(i), '\t' | ' ' | '\r' | '\n') {
                i += 1;
            }
            nl = i - 1;
        } else if !self.block_scalar_keep {
            loop {
                let mut i = nl - 1;
                if self.ch(i) == '\r' {
                    i -= 1;
                }
                let last_char = i; // Drop the line if last char not more indented
                while self.ch(i) == ' ' {
                    i -= 1;
                }
                if self.ch(i) == '\n' && i >= self.pos && i + 1 + indent > last_char {
                    nl = i;
                } else {
                    break;
                }
            }
        }
        self.out.push(SCALAR);
        self.push_to_index(nl + 1, true);
        self.parse_line_start()
    }
    fn parse_plain_scalar(&mut self) -> State {
        let in_flow = self.flow_level > 0;
        let mut end = self.pos - 1;
        let mut i = self.pos - 1;
        loop {
            i += 1;
            let mut ch = self.ch(i);
            if ch == UNDEF {
                break;
            }
            if ch == ':' {
                let next = self.ch(i + 1);
                if is_empty(next) || (in_flow && is_flow_indicator(next)) {
                    break;
                }
                end = i;
            } else if is_empty(ch) {
                let mut next = self.ch(i + 1);
                if ch == '\r' {
                    if next == '\n' {
                        i += 1;
                        ch = '\n';
                        next = self.ch(i + 1);
                    } else {
                        end = i;
                    }
                }
                if next == '#' || (in_flow && is_flow_indicator(next)) {
                    break;
                }
                if ch == '\n' {
                    let cs = self.continue_scalar(i + 1);
                    if cs == -1 {
                        break;
                    }
                    i = i.max(cs - 2); // to advance, but still account for ' #'
                }
            } else {
                if in_flow && is_flow_indicator(ch) {
                    break;
                }
                end = i;
            }
        }
        self.out.push(SCALAR);
        self.push_to_index(end + 1, true);
        if in_flow { State::Flow } else { State::Doc }
    }

    fn push_count(&mut self, n: i64) -> i64 {
        if n <= 0 {
            return 0;
        }
        self.out.push(substring(self.buf, self.pos, self.pos + n));
        self.pos += n;
        n
    }
    fn push_to_index(&mut self, i: i64, allow_empty: bool) -> i64 {
        if i > self.pos && self.pos < self.buf.len() as i64 {
            let s = substring(self.buf, self.pos, i);
            self.out.push(s);
            self.pos += s.len() as i64;
            return s.len() as i64;
        }
        if allow_empty {
            self.out.push(&[]);
        }
        0
    }
    fn push_indicators(&mut self) -> i64 {
        let mut n = 0;
        loop {
            match self.char_at(0) {
                '!' => {
                    n += self.push_tag();
                    n += self.push_spaces(true);
                }
                '&' => {
                    n += self.push_until(is_not_anchor_char);
                    n += self.push_spaces(true);
                }
                // `-` is an error, `?` is one outside flow collections
                '-' | '?' | ':' => {
                    let in_flow = self.flow_level > 0;
                    let ch1 = self.char_at(1);
                    if !(is_empty(ch1) || (in_flow && is_flow_indicator(ch1))) {
                        break;
                    }
                    if !in_flow {
                        self.indent_next = self.indent_value + 1;
                    } else if self.flow_key {
                        self.flow_key = false;
                    }
                    n += self.push_count(1);
                    n += self.push_spaces(true);
                }
                _ => break,
            }
        }
        n
    }
    fn push_tag(&mut self) -> i64 {
        if self.char_at(1) == '<' {
            let mut i = self.pos + 2;
            while !is_empty(self.ch(i)) && self.ch(i) != '>' {
                i += 1;
            }
            return self.push_to_index(if self.ch(i) == '>' { i + 1 } else { i }, false);
        }
        let mut i = self.pos + 1;
        loop {
            let ch = self.ch(i);
            if is_tag_char(ch) {
                i += 1;
            } else if ch == '%' && self.ch(i + 1).is_ascii_hexdigit() && self.ch(i + 2).is_ascii_hexdigit() {
                i += 3;
            } else {
                break;
            }
        }
        self.push_to_index(i, false)
    }
    fn push_newline(&mut self) -> i64 {
        match self.char_at(0) {
            '\n' => self.push_count(1),
            '\r' if self.char_at(1) == '\n' => self.push_count(2),
            _ => 0,
        }
    }
    fn push_spaces(&mut self, allow_tabs: bool) -> i64 {
        let start = self.pos.min(self.buf.len() as i64) as usize;
        let n = self.buf[start..].iter().take_while(|&&c| c == SP || (allow_tabs && c == TAB)).count();
        self.push_count(n as i64)
    }
    fn push_until(&mut self, test: impl Fn(char) -> bool) -> i64 {
        let mut i = self.pos;
        while !test(self.ch(i)) {
            i += 1;
        }
        self.push_to_index(i, false)
    }
}

