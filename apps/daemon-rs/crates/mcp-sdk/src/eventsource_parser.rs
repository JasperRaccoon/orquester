//! Port of `eventsource-parser` 3.1: `text/event-stream` as it comes, in pieces of any size.

/// An event, sent by the empty line after it. One without a `data` line is none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventSourceMessage {
    /// `None` when it had no `id` line, or one with a NUL.
    pub id: Option<String>,
    /// `None` for the default, `message`.
    pub event: Option<String>,
    pub data: String,
}
/// What a piece of the stream had in it.
#[derive(Clone, Debug, PartialEq)]
pub enum Parsed {
    Event(EventSourceMessage),
    /// `retry: <ms>`.
    Retry(i64),
}
/// `createParser(…)`.
#[derive(Default)]
pub struct EventSourceParser {
    /// A line whose end has not come.
    pending: String,
    started: bool,
    event: EventSourceMessage,
    data_lines: usize,
}
impl EventSourceParser {
    pub fn new() -> Self {
        Self::default()
    }
    /// `parser.feed(chunk)`: what is complete with it, in order.
    pub fn feed(&mut self, chunk: &str) -> Vec<Parsed> {
        let mut chunk = chunk;
        if !std::mem::replace(&mut self.started, true) {
            // The bytes of a byte order mark read as three characters.
            chunk = chunk.strip_prefix("\u{ef}\u{bb}\u{bf}").unwrap_or(chunk);
        }
        self.pending += chunk;
        let mut out = vec![];
        // A carriage return left at the end waits for a chunk with another line end.
        if !chunk.contains(['\n', '\r']) {
            return out;
        }
        let text = std::mem::take(&mut self.pending);
        let mut rest = text.as_str();
        while let Some(at) = rest.find(['\n', '\r']) {
            let after = &rest[at + 1..];
            let cr = rest.as_bytes()[at] == b'\r';
            if cr && after.is_empty() {
                // Its line feed may be on the way.
                break;
            }
            self.line(&rest[..at], &mut out);
            rest = if cr { after.strip_prefix('\n').unwrap_or(after) } else { after };
        }
        self.pending = rest.into();
        out
    }
    /// `parser.reset()`: as new; what is not complete is lost.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    fn line(&mut self, line: &str, out: &mut Vec<Parsed>) {
        if line.is_empty() {
            let event = std::mem::take(&mut self.event);
            if std::mem::take(&mut self.data_lines) > 0 {
                out.push(Parsed::Event(event));
            }
            return;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event.event = Some(value.to_string()).filter(|v| !v.is_empty()),
            "data" => {
                if self.data_lines > 0 {
                    self.event.data.push('\n');
                }
                self.event.data += value;
                self.data_lines += 1;
            }
            "id" => self.event.id = Some(value.to_string()).filter(|v| !v.contains('\0')),
            "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                out.push(Parsed::Retry(rt::num::parse_int(value, 10) as i64));
            }
            // Comments, and fields there are none of.
            _ => {}
        }
    }
}
