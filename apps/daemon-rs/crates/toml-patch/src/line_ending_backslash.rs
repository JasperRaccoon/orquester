//! Port of `line-ending-backslash.ts`: rewrites a `"""` string whose lines end in a continuation backslash, keeping
//! its line layout.
use crate::js::{is_ws, len16, split_lines};

#[derive(Clone, Default)]
struct Segment {
    indent: String,
    content: String,
    trailing_ws: String,
    has_backslash: bool,
}
impl Segment {
    fn text(&self) -> String {
        format!("{}{}", self.content, self.trailing_ws)
    }
}

fn is_blank(line: &str) -> bool {
    line.bytes().all(|b| b == b' ' || b == b'\t')
}
fn leading_blank(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}
fn trailing_backslashes(line: &str) -> usize {
    line.len() - line.trim_end_matches('\\').len()
}
/// `/(?<!\\)\\n/`: an escaped newline rather than an escaped backslash before an `n`.
fn has_encoded_newline(text: &str) -> bool {
    text.match_indices("\\n").any(|(at, _)| !text[..at].ends_with('\\'))
}
fn trailing_space_count(text: &str) -> i64 {
    len16(text) - len16(text.trim_end_matches(is_ws))
}

/// Greedy word packer. The whitespace a line breaks at stays on it, before the continuation backslash.
fn pack_content(input: &str, max_length: i64) -> Vec<String> {
    // `/\S+| +/g`: words and runs of spaces.
    let mut tokens: Vec<&str> = Vec::new();
    let mut rest = input;
    while let Some(first) = rest.chars().next() {
        let end = if first == ' ' {
            rest.find(|c| c != ' ')
        } else if is_ws(first) {
            rest = &rest[first.len_utf8()..];
            continue;
        } else {
            rest.find(is_ws)
        };
        let (token, tail) = rest.split_at(end.unwrap_or(rest.len()));
        tokens.push(token);
        rest = tail;
    }
    let mut lines = Vec::new();
    let mut ti = 0;
    while let Some(first) = tokens.get(ti) {
        let mut line = (*first).to_owned();
        ti += 1;
        while let Some(space) = tokens.get(ti).filter(|t| t.starts_with(' ')) {
            let Some(word) = tokens.get(ti + 1) else {
                // A trailing space with no following word is dropped.
                ti += 1;
                break;
            };
            line.push_str(space);
            if len16(&line) + len16(word) > max_length {
                ti += 1;
                break;
            }
            line.push_str(word);
            ti += 2;
        }
        lines.push(line);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// The rebuilt raw text, or `None` when the value cannot be written with continuations (leading spaces, or a number of
/// trailing spaces that differs from the original's). `escaped` may hold real newlines.
pub(crate) fn rebuild_line_continuation(existing_raw: &str, escaped: &str) -> Option<String> {
    let newline = match existing_raw.find('\n') {
        Some(at) if existing_raw[..at].ends_with('\r') => "\r\n",
        _ => "\n",
    };
    let existing_raw = split_lines(existing_raw).join(newline);
    let delimiter = "\"\"\"";
    let prefixes = [format!("{delimiter}\\{newline}"), format!("{delimiter}{newline}"), delimiter.to_owned()];
    let opening = prefixes.iter().find(|p| existing_raw.starts_with(p.as_str())).cloned().unwrap_or_default();
    let leading_newline_opening = opening == prefixes[1];

    let body_end = existing_raw.len().saturating_sub(delimiter.len());
    let body = existing_raw.get(opening.len()..body_end).unwrap_or("");
    let mut raw_lines: Vec<&str> = body.split(newline).collect();
    let closing_indent = match raw_lines.last() {
        Some(last) if raw_lines.len() > 1 && is_blank(last) => {
            let last = *last;
            raw_lines.pop();
            Some(last)
        }
        _ => None,
    };

    let mut content: Vec<Segment> = Vec::new();
    // The blank lines between content segment `i` and the next one.
    let mut blank_groups: Vec<Vec<&str>> = Vec::new();
    let mut blanks: Vec<&str> = Vec::new();
    for line in raw_lines {
        if is_blank(line) {
            blanks.push(line);
            continue;
        }
        if !content.is_empty() {
            blank_groups.push(std::mem::take(&mut blanks));
        }
        blanks.clear();
        // An odd count of trailing backslashes: the last one continues the line.
        let has_backslash = trailing_backslashes(line) % 2 == 1;
        let stripped = if has_backslash { &line[..line.len() - 1] } else { line };
        let indent = leading_blank(stripped);
        let text = stripped[indent.len()..].trim_end_matches([' ', '\t']);
        content.push(Segment {
            indent: indent.into(),
            content: text.into(),
            trailing_ws: stripped[indent.len() + text.len()..].into(),
            has_backslash,
        });
    }
    let count = content.len();
    let max_length = content.iter().map(|s| len16(&s.content) + len16(&s.trailing_ws)).max().unwrap_or(1).max(1);
    let cont_proto =
        content.iter().rev().find(|s| s.has_backslash).or_else(|| content.last()).cloned().unwrap_or_default();
    let tail_proto = content.last().unwrap_or(&cont_proto).clone();
    let tail_backslash = if tail_proto.has_backslash && !tail_proto.content.is_empty() { "\\" } else { "" };

    // A line without a continuation before the tail: its newline is part of the value, so real line breaks are kept.
    let literal_break_style = content.iter().rev().skip(1).any(|s| !s.has_backslash);
    // After `"""<NL>` the first line's indentation belongs to the value.
    let first_indent = if leading_newline_opening && count > 0 { leading_blank(escaped) } else { "" };
    let indent_at = |index: usize, fallback: &str| match content.get(index) {
        Some(_) if leading_newline_opening && index == 0 => first_indent.to_owned(),
        Some(segment) => segment.indent.clone(),
        None => fallback.to_owned(),
    };

    let mut rebuilt: Vec<String> = Vec::new();
    let push_blanks = |rebuilt: &mut Vec<String>, index: usize| {
        rebuilt.extend(blank_groups.get(index).into_iter().flatten().map(|l| (*l).to_owned()));
    };
    let finish = |rebuilt: Vec<String>| {
        let lines = rebuilt.join(newline);
        // The backslash of an empty tail only skipped the whitespace before the delimiter: close inline then.
        match closing_indent.filter(|_| !(tail_proto.has_backslash && tail_proto.content.is_empty())) {
            Some(indent) => format!("{opening}{lines}{newline}{indent}{delimiter}"),
            None => format!("{opening}{lines}{delimiter}"),
        }
    };
    let ends_in_space = |text: &str| text.ends_with(is_ws);

    let mut new_lines: Vec<String> = Vec::new();
    let mut literal_path = false;
    let mut paragraph_ends: Vec<usize> = Vec::new();
    // Where each logical line after the first starts, with the indentation the value gives it.
    let mut logical_starts: Vec<(usize, String)> = Vec::new();

    // A CRLF value in an LF string would leave stray carriage returns behind.
    if literal_break_style && escaped.contains(newline) && (newline == "\r\n" || !escaped.contains("\r\n")) {
        literal_path = true;
        let logical: Vec<&str> = escaped.split(newline).collect();
        let first = logical.first().and_then(|l| l.get(first_indent.len()..)).unwrap_or("");
        if first.starts_with(' ') {
            return None;
        }
        let last = logical.last().copied().unwrap_or("");
        if !last.is_empty() && trailing_space_count(last) != len16(&tail_proto.trailing_ws) {
            return None;
        }
        for (li, raw_line) in logical.iter().enumerate() {
            let adjusted = if li == 0 { first } else { raw_line };
            let indent = leading_blank(adjusted);
            let packed = pack_content(&adjusted[indent.len()..], max_length);
            if li > 0 {
                logical_starts.push((new_lines.len(), indent.to_owned()));
            }
            new_lines.extend(packed);
            if li < logical.len() - 1 {
                paragraph_ends.push(new_lines.len() - 1);
            }
        }
    } else {
        let encoded = escaped.replace("\r\n", "\\r\\n").replace('\n', "\\n");
        let input = encoded.get(first_indent.len()..).unwrap_or("");
        if !input.is_empty()
            && (input.starts_with(' ') || trailing_space_count(input) != len16(&tail_proto.trailing_ws))
        {
            return None;
        }
        // Unchanged leading and trailing lines stay as they are; only the middle is packed again.
        if !literal_break_style {
            let mut preserved = 0;
            let mut consumed = 0;
            for segment in content.iter().take(count.saturating_sub(1)) {
                let text = segment.text();
                if !segment.has_backslash || !input[consumed..].starts_with(&text) {
                    break;
                }
                preserved += 1;
                consumed += text.len();
            }
            let mut suffix_count = 0;
            let mut suffix_start = input.len();
            for segment in content[preserved..].iter().rev() {
                let text = segment.text();
                if text.is_empty() || !input[consumed..suffix_start].ends_with(&text) {
                    break;
                }
                suffix_count += 1;
                suffix_start -= text.len();
            }
            let push_preserved = |rebuilt: &mut Vec<String>| {
                for (i, segment) in content.iter().take(preserved).enumerate() {
                    rebuilt.push(format!("{}{}\\", segment.indent, segment.text()));
                    if i + 1 < preserved {
                        push_blanks(rebuilt, i);
                    }
                }
            };

            let middle = &input[consumed..suffix_start];
            if suffix_count > 0 && !middle.starts_with(' ') {
                push_preserved(&mut rebuilt);
                let first_suffix = count - suffix_count;
                if !middle.is_empty() {
                    let lines = pack_content(middle, max_length);
                    let encoded_newlines = has_encoded_newline(&lines.concat());
                    if preserved > 0 && !encoded_newlines {
                        push_blanks(&mut rebuilt, preserved - 1);
                    }
                    for (j, line) in lines.iter().enumerate() {
                        let indent = indent_at(preserved + j, &cont_proto.indent);
                        let trailing = if !ends_in_space(line) && middle.ends_with(' ') { " " } else { "" };
                        rebuilt.push(format!("{indent}{line}{trailing}\\"));
                        if j + 1 < lines.len() && !encoded_newlines {
                            push_blanks(&mut rebuilt, preserved + j);
                        }
                    }
                    if !encoded_newlines && first_suffix > 0 {
                        push_blanks(&mut rebuilt, first_suffix - 1);
                    }
                } else if preserved > 0 {
                    push_blanks(&mut rebuilt, preserved - 1);
                }
                for (i, segment) in content.iter().enumerate().skip(first_suffix) {
                    if i > first_suffix {
                        push_blanks(&mut rebuilt, i - 1);
                    }
                    let backslash =
                        if i + 1 < count || (segment.has_backslash && !segment.content.is_empty()) { "\\" } else { "" };
                    rebuilt.push(format!("{}{}{backslash}", segment.indent, segment.text()));
                }
                return Some(finish(rebuilt));
            }

            let remaining = &input[consumed..];
            if preserved > 0 && !remaining.starts_with(' ') {
                push_preserved(&mut rebuilt);
                if remaining.is_empty() {
                    // The value now ends at a preserved line, which becomes the tail.
                    if let (Some(line), Some(last)) = (rebuilt.last_mut(), content.get(preserved - 1)) {
                        let backslash = if tail_proto.has_backslash && !last.content.is_empty() { "\\" } else { "" };
                        *line = format!("{}{}{}{backslash}", last.indent, last.content, tail_proto.trailing_ws);
                    }
                } else {
                    let lines = pack_content(remaining, max_length);
                    let encoded_newlines = has_encoded_newline(&lines.concat());
                    if !encoded_newlines {
                        push_blanks(&mut rebuilt, preserved - 1);
                    }
                    for (j, line) in lines.iter().enumerate() {
                        let is_last = j + 1 == lines.len();
                        let proto = if is_last { &tail_proto } else { &cont_proto };
                        let indent = indent_at(preserved + j, &proto.indent);
                        if is_last {
                            rebuilt.push(format!("{indent}{line}{}{tail_backslash}", tail_proto.trailing_ws));
                        } else {
                            let trailing = if ends_in_space(line) { "" } else { " " };
                            rebuilt.push(format!("{indent}{line}{trailing}\\"));
                            if !encoded_newlines {
                                push_blanks(&mut rebuilt, preserved + j);
                            }
                        }
                    }
                }
                return Some(finish(rebuilt));
            }
        }
        new_lines = pack_content(input, max_length);
    }

    let encoded_newlines = has_encoded_newline(&new_lines.concat());
    for (i, line) in new_lines.iter().enumerate() {
        let is_last = i + 1 == new_lines.len();
        let paragraph_end = paragraph_ends.contains(&i);
        let tail_like = is_last || paragraph_end;
        let indent = match logical_starts.iter().find(|(start, _)| *start == i) {
            Some((_, indent)) => indent.clone(),
            None => indent_at(i, if tail_like { &tail_proto.indent } else { &cont_proto.indent }),
        };
        let (trailing, backslash) = if is_last {
            (tail_proto.trailing_ws.as_str(), tail_backslash)
        } else if paragraph_end {
            // No backslash: the newline that follows is part of the value.
            (tail_proto.trailing_ws.as_str(), "")
        } else {
            (if ends_in_space(line) { "" } else { " " }, "\\")
        };
        rebuilt.push(format!("{indent}{line}{trailing}{backslash}"));
        if !is_last && !paragraph_end && !literal_path && !encoded_newlines {
            push_blanks(&mut rebuilt, i);
        }
    }
    Some(finish(rebuilt))
}
