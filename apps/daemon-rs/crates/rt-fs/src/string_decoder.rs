//! `node:string_decoder` for UTF-8, the only encoding the daemon decodes incrementally.

/// Turns chunks of bytes into text without splitting a character across two of them.
/// Invalid bytes become U+FFFD, exactly where Node puts them.
#[derive(Clone, Debug, Default)]
pub struct StringDecoder {
    held: Vec<u8>,
    missing: usize,
}

impl StringDecoder {
    /// `new StringDecoder("utf8")`.
    pub fn new() -> Self {
        Self::default()
    }
    /// `decoder.write(chunk)`: the text that is complete so far.
    pub fn write(&mut self, chunk: &[u8]) -> String {
        let mut data = chunk;
        let mut out = String::new();
        if self.missing > 0 {
            let run = data.iter().take(self.missing).take_while(|b| **b & 0xC0 == 0x80).count();
            if run < self.missing.min(data.len()) {
                // Not a continuation byte: the held character ends here, broken.
                self.missing = 0;
            } else {
                self.missing -= run;
            }
            self.held.extend_from_slice(&data[..run]);
            data = &data[run..];
            if self.missing == 0 {
                out.push_str(&String::from_utf8_lossy(&std::mem::take(&mut self.held)));
            }
        }
        if data.is_empty() {
            return out;
        }
        let keep = self.incomplete_tail(data);
        let (body, tail) = data.split_at(data.len() - keep);
        self.held.extend_from_slice(tail);
        out.push_str(&String::from_utf8_lossy(body));
        out
    }
    /// How many bytes at the end of `data` start a character it does not finish.
    fn incomplete_tail(&mut self, data: &[u8]) -> usize {
        for (n, byte) in data.iter().rev().enumerate().take(4) {
            let length = match byte {
                0x00..=0x7F if n == 0 => return 0,
                b if b & 0xC0 == 0x80 => continue,
                b if b & 0xE0 == 0xC0 => 2,
                b if b & 0xF0 == 0xE0 => 3,
                b if b & 0xF8 == 0xF0 => 4,
                _ => return 0,
            };
            let have = n + 1;
            if have >= length {
                return 0;
            }
            self.missing = length - have;
            return have;
        }
        0
    }
    /// `decoder.end()`: what a truncated last character reads as (`""` when nothing is held).
    pub fn end(&mut self) -> String {
        self.missing = 0;
        String::from_utf8_lossy(&std::mem::take(&mut self.held)).into_owned()
    }
    /// `decoder.end(chunk)`.
    pub fn end_with(&mut self, chunk: &[u8]) -> String {
        self.write(chunk) + &self.end()
    }
}
