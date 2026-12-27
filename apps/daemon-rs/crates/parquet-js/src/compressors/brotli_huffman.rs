//! Brotli's bit reader and prefix codes (`brotli.bitreader.js`, `brotli.huffman.js`).
use crate::reader::undefined_read;
use rt_core::{Error, Result};

const READ_SIZE: usize = 4096;
pub(super) const INPUT_MASK: usize = 2 * READ_SIZE - 1;

/// The input, through a ring of two blocks: how the original notices the end of it depends on the ring.
pub(super) struct BitReader<'a> {
    input: &'a [u8],
    input_at: usize,
    pub ring: Vec<u8>,
    ring_at: usize,
    pub value: u32,
    pub pos: usize,
    pub bit_pos: u32,
    pub bit_end: u32,
    ended: bool,
}
impl<'a> BitReader<'a> {
    pub fn new(input: &'a [u8]) -> Result<Self> {
        let mut reader = BitReader { input, input_at: 0, ring: vec![0; 2 * READ_SIZE + 32], ring_at: 0, value: 0, pos: 0, bit_pos: 0, bit_end: 0, ended: false };
        reader.reset()?;
        Ok(reader)
    }
    pub fn reset(&mut self) -> Result<()> {
        (self.ring_at, self.value, self.pos, self.bit_pos, self.bit_end, self.ended) = (0, 0, 0, 0, 0, false);
        self.read_more()?;
        for i in 0..4 {
            self.value |= u32::from(self.ring[self.pos]) << (8 * i);
            self.pos += 1;
        }
        Ok(())
    }
    /// Reads input straight into `out`: how much there was.
    pub fn read_input(&mut self, out: &mut [u8]) -> usize {
        let count = out.len().min(self.input.len() - self.input_at);
        out[..count].copy_from_slice(&self.input[self.input_at..self.input_at + count]);
        self.input_at += count;
        count
    }
    /// Keeps at least 32 bytes ahead, zeros after the end; an error once the end has been passed.
    pub fn read_more(&mut self) -> Result<()> {
        if self.bit_end > 256 {
            return Ok(());
        }
        if self.ended {
            if self.bit_pos > self.bit_end {
                return Err(Error::new(format!("Unexpected end of input {} {}", self.bit_pos, self.bit_end)));
            }
            return Ok(());
        }
        let to = self.ring_at;
        let count = READ_SIZE.min(self.input.len() - self.input_at);
        self.ring[to..to + count].copy_from_slice(&self.input[self.input_at..self.input_at + count]);
        self.input_at += count;
        if count < READ_SIZE {
            self.ended = true;
            self.ring[to + count..to + count + 32].fill(0);
        }
        if to == 0 {
            self.ring.copy_within(..32, 2 * READ_SIZE);
            self.ring_at = READ_SIZE;
        } else {
            self.ring_at = 0;
        }
        self.bit_end = self.bit_end.wrapping_add(count as u32 * 8);
        Ok(())
    }
    fn fill(&mut self) {
        while self.bit_pos >= 8 {
            self.value = self.value >> 8 | u32::from(self.ring[self.pos & INPUT_MASK]) << 24;
            self.pos += 1;
            self.bit_pos -= 8;
            self.bit_end = self.bit_end.wrapping_sub(8);
        }
    }
    pub fn read_bits(&mut self, count: u32) -> u32 {
        if self.bit_pos + count > 32 {
            self.fill();
        }
        let value = self.value.wrapping_shr(self.bit_pos) & ((1 << count) - 1);
        self.bit_pos += count;
        value
    }
}

/// Bits used, and the symbol or the offset of a second level table.
#[derive(Clone, Copy, Default)]
pub(super) struct Code {
    bits: u8,
    value: u16,
}
/// What a hole in the original's arrays is here.
const HOLE: Code = Code { bits: u8::MAX, value: 0 };

const TABLE_BITS: u32 = 8;
const MAX_LENGTH: usize = 15;
const CODE_LENGTH_CODES: usize = 18;
const CODE_LENGTH_ORDER: [usize; CODE_LENGTH_CODES] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];

fn set(table: &mut Vec<Code>, at: usize, code: Code) {
    if at >= table.len() {
        table.resize(at + 1, HOLE);
    }
    table[at] = code;
}
fn next_key(key: usize, length: usize) -> usize {
    let mut step = 1usize << (length - 1);
    while key & step != 0 {
        step >>= 1;
    }
    (key & step.wrapping_sub(1)) + step
}
fn replicate(table: &mut Vec<Code>, at: usize, step: usize, end: usize, code: Code) {
    for i in (0..end).step_by(step).rev() {
        set(table, at + i, code);
    }
}

/// Fills `tables` from `start` with a root table of `root_bits` and its second level tables: their size.
fn build_table(tables: &mut Vec<Code>, start: usize, root_bits: u32, lengths: &[u8]) -> usize {
    let mut counts = [0i32; MAX_LENGTH + 1];
    for length in lengths {
        counts[usize::from(*length)] += 1;
    }
    let mut symbols: Vec<u16> = (0..lengths.len() as u16).filter(|s| lengths[usize::from(*s)] != 0).collect();
    symbols.sort_by_key(|s| lengths[usize::from(*s)]);
    let mut size = 1usize << root_bits;
    let mut total = size;
    if let [only] = symbols[..] {
        for i in 0..total {
            set(tables, start + i, Code { bits: 0, value: only });
        }
        return total;
    }
    let mut symbols = symbols.into_iter();
    let mut table = start;
    let mut key = 0usize;
    for (length, count) in counts.iter().enumerate().take(root_bits as usize + 1).skip(1) {
        for _ in 0..*count {
            replicate(tables, table + key, 1 << length, size, Code { bits: length as u8, value: symbols.next().unwrap_or(0) });
            key = next_key(key, length);
        }
    }
    let mask = total - 1;
    let mut low = usize::MAX;
    for length in root_bits as usize + 1..=MAX_LENGTH {
        while counts[length] > 0 {
            if key & mask != low {
                table += size;
                let mut bits = length;
                let mut left = 1i32 << (length - root_bits as usize);
                while bits < MAX_LENGTH {
                    left -= counts[bits];
                    if left <= 0 {
                        break;
                    }
                    bits += 1;
                    left <<= 1;
                }
                size = 1 << (bits - root_bits as usize);
                total += size;
                low = key & mask;
                set(tables, start + low, Code { bits: bits as u8, value: (table - start - low) as u16 });
            }
            counts[length] -= 1;
            let code = Code { bits: (length - root_bits as usize) as u8, value: symbols.next().unwrap_or(0) };
            replicate(tables, table + (key >> root_bits), 1 << (length - root_bits as usize), size, code);
            key = next_key(key, length);
        }
    }
    total
}

/// Reads a prefix code of `alphabet` symbols into `tables` at `start`: its size.
pub(super) fn read_huffman_code(alphabet: usize, tables: &mut Vec<Code>, start: usize, reader: &mut BitReader) -> Result<usize> {
    let mut lengths = vec![0u8; alphabet];
    reader.read_more()?;
    let skip = reader.read_bits(2) as usize;
    if skip == 1 {
        let max_bits = usize::BITS - (alphabet - 1).leading_zeros();
        let count = reader.read_bits(2) as usize + 1;
        let mut symbols = [0usize; 4];
        for symbol in &mut symbols[..count] {
            *symbol = reader.read_bits(max_bits) as usize % alphabet;
            lengths[*symbol] = 2;
        }
        lengths[symbols[0]] = 1;
        let used = &symbols[..count];
        if used.iter().enumerate().any(|(i, s)| used[..i].contains(s)) {
            return Err(Error::new("[ReadHuffmanCode] invalid symbols"));
        }
        if count == 2 {
            lengths[symbols[1]] = 1;
        } else if count == 4 {
            if reader.read_bits(1) != 0 {
                lengths[symbols[2]] = 3;
                lengths[symbols[3]] = 3;
            } else {
                lengths[symbols[0]] = 2;
            }
        }
    } else {
        // The code length code's own lengths, in a fixed code.
        const FIXED: [(u32, u8); 16] =
            [(2, 0), (2, 4), (2, 3), (3, 2), (2, 0), (2, 4), (2, 3), (4, 1), (2, 0), (2, 4), (2, 3), (3, 2), (2, 0), (2, 4), (2, 3), (4, 5)];
        let mut code_lengths = [0u8; CODE_LENGTH_CODES];
        let (mut space, mut codes) = (32i32, 0);
        for slot in &CODE_LENGTH_ORDER[skip..] {
            if space <= 0 {
                break;
            }
            reader.fill();
            let (bits, length) = FIXED[(reader.value >> reader.bit_pos & 15) as usize];
            reader.bit_pos += bits;
            code_lengths[*slot] = length;
            if length != 0 {
                space -= 32 >> length;
                codes += 1;
            }
        }
        if codes != 1 && space != 0 {
            return Err(Error::new("[ReadHuffmanCode] invalid num_codes or space"));
        }
        read_code_lengths(&code_lengths, &mut lengths, reader)?;
    }
    Ok(build_table(tables, start, TABLE_BITS, &lengths))
}

fn read_code_lengths(code_lengths: &[u8], lengths: &mut [u8], reader: &mut BitReader) -> Result<()> {
    let mut table = vec![Code::default(); 32];
    build_table(&mut table, 0, 5, code_lengths);
    let (mut symbol, mut previous, mut repeat, mut repeated, mut space) = (0usize, 8u8, 0u32, 0u8, 32768i64);
    while symbol < lengths.len() && space > 0 {
        reader.read_more()?;
        reader.fill();
        let code = table[(reader.value >> reader.bit_pos & 31) as usize];
        reader.bit_pos += u32::from(code.bits);
        let length = code.value as u8;
        if length < 16 {
            repeat = 0;
            lengths[symbol] = length;
            symbol += 1;
            if length != 0 {
                previous = length;
                space -= 32768 >> length;
            }
            continue;
        }
        let extra = u32::from(length) - 14;
        let new = if length == 16 { previous } else { 0 };
        if repeated != new {
            repeat = 0;
            repeated = new;
        }
        let before = repeat;
        if repeat > 0 {
            repeat = (repeat - 2) << extra;
        }
        repeat += reader.read_bits(extra) + 3;
        let count = (repeat - before) as usize;
        let slots = lengths.get_mut(symbol..symbol + count).ok_or_else(|| Error::new("[ReadHuffmanCodeLengths] symbol + repeat_delta > num_symbols"))?;
        slots.fill(repeated);
        symbol += count;
        if repeated != 0 {
            space -= (count as i64) << (15 - repeated);
        }
    }
    if space != 0 { Err(Error::new(format!("[ReadHuffmanCodeLengths] space = {space}"))) } else { Ok(()) }
}

pub(super) fn read_symbol(table: &[Code], at: usize, reader: &mut BitReader) -> Result<usize> {
    let code = |at: usize| table.get(at).filter(|c| c.bits != u8::MAX).copied().ok_or_else(|| undefined_read("bits"));
    reader.fill();
    let mut at = at + (reader.value >> reader.bit_pos & 0xff) as usize;
    let mut found = code(at)?;
    if u32::from(found.bits) > TABLE_BITS {
        let bits = u32::from(found.bits) - TABLE_BITS;
        reader.bit_pos += TABLE_BITS;
        at += usize::from(found.value) + (reader.value >> reader.bit_pos & ((1 << bits) - 1)) as usize;
        found = code(at)?;
    }
    reader.bit_pos += u32::from(found.bits);
    Ok(found.value.into())
}
