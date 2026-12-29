//! Brotli (`brotli.js` and its parts: MIT, Devon Govett; Apache 2.0, Google).
use super::brotli_huffman::{BitReader, Code, INPUT_MASK, read_huffman_code, read_symbol};
use super::brotli_tables::{CONTEXT_LOOKUP, TRANSFORMS};
use super::{gzip, output};
use rt_core::{Error, Result};
use std::sync::LazyLock;

/// Room for one prefix code of a block type or length.
const MAX_TABLE: usize = 1080;
const SHORT_CODES: i64 = 16;
const SHORT_CODE_INDEX: [usize; 16] = [3, 2, 1, 0, 3, 3, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2];
const SHORT_CODE_OFFSET: [i64; 16] = [0, 0, 0, 0, -1, 1, -2, 2, -3, 3, -1, 1, -2, 2, -3, 3];

/// Words of 4 to 24 letters; where each length starts and how many bits number its words.
const WORD_OFFSETS: [usize; 25] = [
    0, 0, 0, 0, 0, 4096, 9216, 21504, 35840, 44032, 53248, 63488, 74752, 87040, 93696, 100864, 104704, 106752, 108928, 113536, 115968, 118528, 119872,
    121280, 122016,
];
const WORD_BITS: [u32; 25] = [0, 0, 0, 0, 10, 10, 11, 11, 10, 10, 10, 10, 10, 9, 9, 8, 7, 7, 8, 7, 7, 6, 6, 5, 5];
static DICTIONARY: LazyLock<Vec<u8>> = LazyLock::new(|| gzip::decompress_gzip(include_bytes!("brotli_dictionary.gz"), 122_784).unwrap_or_default());

const CONTEXT_OFFSETS: [usize; 8] = [1024, 1536, 1280, 1536, 0, 256, 768, 512];
/// Offset and extra bits by code.
const BLOCK_LENGTHS: [(u32, u32); 26] = [
    (1, 2), (5, 2), (9, 2), (13, 2), (17, 3), (25, 3), (33, 3), (41, 3), (49, 4), (65, 4), (81, 4), (97, 4), (113, 5), (145, 5), (177, 5), (209, 5),
    (241, 6), (305, 6), (369, 7), (497, 8), (753, 9), (1265, 10), (2289, 11), (4337, 12), (8433, 13), (16625, 24),
];
const INSERT_LENGTHS: [(u32, u32); 24] = [
    (0, 0), (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 1), (8, 1), (10, 2), (14, 2), (18, 3), (26, 3), (34, 4), (50, 4), (66, 5), (98, 5),
    (130, 6), (194, 7), (322, 8), (578, 9), (1090, 10), (2114, 12), (6210, 14), (22594, 24),
];
const COPY_LENGTHS: [(u32, u32); 24] = [
    (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 1), (12, 1), (14, 2), (18, 2), (22, 3), (30, 3), (38, 4), (54, 4),
    (70, 5), (102, 5), (134, 6), (198, 7), (326, 8), (582, 9), (1094, 10), (2118, 24),
];
const INSERT_RANGES: [usize; 9] = [0, 0, 8, 8, 0, 16, 8, 16, 16];
const COPY_RANGES: [usize; 9] = [0, 8, 0, 8, 16, 0, 16, 8, 16];

/// `BrotliOutput`. When the data declares more than the page, the original goes on in a larger copy and returns
/// the first array as it was: `kept`.
struct Output {
    buffer: Vec<u8>,
    at: usize,
    kept: Option<Vec<u8>>,
}
impl Output {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let to = self.buffer.get_mut(self.at..self.at + bytes.len()).ok_or_else(|| Error::new("brotli output buffer is not large enough"))?;
        to.copy_from_slice(bytes);
        self.at += bytes.len();
        Ok(())
    }
}

/// The block type and length state of literals, commands or distances.
struct Blocks {
    kinds: usize,
    type_codes: Vec<Code>,
    length_codes: Vec<Code>,
    kind: usize,
    recent: [usize; 2],
    recent_at: usize,
    left: u32,
}
impl Blocks {
    fn read_length(&self, reader: &mut BitReader) -> Result<u32> {
        let (offset, bits) = BLOCK_LENGTHS.get(read_symbol(&self.length_codes, 0, reader)?).ok_or_else(|| Error::undefined_read("offset"))?;
        Ok(offset + reader.read_bits(*bits))
    }
    /// Takes one from the block, after moving to the next when it is used up: whether it moved.
    fn step(&mut self, reader: &mut BitReader) -> Result<bool> {
        let moved = self.left == 0;
        if moved {
            let mut kind = match read_symbol(&self.type_codes, 0, reader)? {
                0 => self.recent[self.recent_at & 1],
                1 => self.recent[self.recent_at.wrapping_sub(1) & 1] + 1,
                code => code - 2,
            };
            if kind >= self.kinds {
                kind -= self.kinds;
            }
            self.kind = kind;
            self.recent[self.recent_at & 1] = kind;
            self.recent_at += 1;
            self.left = self.read_length(reader)?;
        }
        self.left = self.left.wrapping_sub(1);
        Ok(moved)
    }
}

/// Prefix codes of one alphabet.
struct TreeGroup {
    codes: Vec<Code>,
    trees: Vec<usize>,
}
impl TreeGroup {
    fn read(alphabet: usize, count: usize, reader: &mut BitReader) -> Result<Self> {
        let mut group = TreeGroup { codes: Vec::new(), trees: Vec::with_capacity(count) };
        let mut next = 0;
        for _ in 0..count {
            group.trees.push(next);
            next += read_huffman_code(alphabet, &mut group.codes, next, reader)?;
        }
        Ok(group)
    }
    fn symbol(&self, tree: usize, reader: &mut BitReader) -> Result<usize> {
        let tree = self.trees.get(tree).ok_or_else(|| Error::undefined_read("bits"))?;
        read_symbol(&self.codes, *tree, reader)
    }
}

fn read_window_bits(reader: &mut BitReader) -> u32 {
    if reader.read_bits(1) == 0 {
        return 16;
    }
    match reader.read_bits(3) {
        0 => match reader.read_bits(3) {
            0 => 17,
            n => 8 + n,
        },
        n => 17 + n,
    }
}
/// 0 to 255, in 1 to 11 bits.
fn read_uint8(reader: &mut BitReader) -> usize {
    if reader.read_bits(1) == 0 {
        return 0;
    }
    let bits = reader.read_bits(3);
    (if bits == 0 { 1 } else { reader.read_bits(bits) + (1 << bits) }) as usize
}

#[derive(Default)]
struct MetaBlock {
    length: usize,
    last: bool,
    uncompressed: bool,
    metadata: bool,
}
fn read_meta_block(reader: &mut BitReader) -> Result<MetaBlock> {
    let mut block = MetaBlock { last: reader.read_bits(1) != 0, ..MetaBlock::default() };
    if block.last && reader.read_bits(1) != 0 {
        return Ok(block);
    }
    let nibbles = reader.read_bits(2) + 4;
    let (count, bits, what) = if nibbles == 7 {
        block.metadata = true;
        if reader.read_bits(1) != 0 {
            return Err(Error::new("Invalid reserved bit"));
        }
        let bytes = reader.read_bits(2);
        if bytes == 0 {
            return Ok(block);
        }
        (bytes, 8, "byte")
    } else {
        (nibbles, 4, "nibble")
    };
    for i in 0..count {
        let part = reader.read_bits(bits);
        if i + 1 == count && count > (if bits == 8 { 1 } else { 4 }) && part == 0 {
            return Err(Error::new(format!("Invalid size {what}")));
        }
        block.length |= (part as usize) << (i * bits);
    }
    block.length += 1;
    if !block.last && !block.metadata {
        block.uncompressed = reader.read_bits(1) != 0;
    }
    Ok(block)
}

fn read_context_map(size: usize, reader: &mut BitReader) -> Result<(usize, Vec<u8>)> {
    reader.read_more()?;
    let trees = read_uint8(reader) + 1;
    let mut map = vec![0u8; size];
    if trees <= 1 {
        return Ok((trees, map));
    }
    let max_run = if reader.read_bits(1) != 0 { reader.read_bits(4) as usize + 1 } else { 0 };
    let mut table = vec![Code::default(); MAX_TABLE];
    read_huffman_code(trees + max_run, &mut table, 0, reader)?;
    let mut i = 0;
    while i < size {
        reader.read_more()?;
        let code = read_symbol(&table, 0, reader)?;
        if code == 0 {
            i += 1;
        } else if code <= max_run {
            i += (1 << code) + reader.read_bits(code as u32) as usize;
            if i > size {
                return Err(Error::new("[DecodeContextMap] i >= context_map_size"));
            }
        } else {
            map[i] = (code - max_run) as u8;
            i += 1;
        }
    }
    if reader.read_bits(1) != 0 {
        let mut front: Vec<u8> = (0..=255).collect();
        for slot in &mut map {
            let index = usize::from(*slot);
            *slot = front[index];
            front[..=index].rotate_right(1);
        }
    }
    Ok((trees, map))
}

/// An uncompressed meta-block: `length` bytes to the ring at `pos`.
fn copy_uncompressed(out: &mut Output, mut length: usize, pos: usize, ring: &mut [u8], ring_size: usize, reader: &mut BitReader) -> Result<()> {
    let mut at = pos & (ring_size - 1);
    if length < 8 || u64::from(reader.bit_pos) + ((length as u64) << 3) < u64::from(reader.bit_end) {
        for _ in 0..length {
            reader.read_more()?;
            ring[at] = reader.read_bits(8) as u8;
            at += 1;
            if at == ring_size {
                out.write(&ring[..ring_size])?;
                at = 0;
            }
        }
        return Ok(());
    }
    if reader.bit_end < 32 {
        return Err(Error::new("copyUncompressedBlockToOutput: br.bit_end_pos_ < 32"));
    }
    let mut from = reader.pos & INPUT_MASK;
    while reader.bit_pos < 32 {
        ring[at] = (reader.value >> reader.bit_pos) as u8;
        reader.bit_pos += 8;
        at += 1;
        length -= 1;
    }
    let mut buffered = ((reader.bit_end as i32).wrapping_sub(reader.bit_pos as i32) >> 3).max(0) as usize;
    if from + buffered > INPUT_MASK {
        let tail = INPUT_MASK + 1 - from;
        ring[at..at + tail].copy_from_slice(&reader.ring[from..from + tail]);
        buffered -= tail;
        at += tail;
        length = length.saturating_sub(tail);
        from = 0;
    }
    ring[at..at + buffered].copy_from_slice(&reader.ring[from..from + buffered]);
    at += buffered;
    length = length.saturating_sub(buffered);
    if at >= ring_size {
        out.write(&ring[..ring_size])?;
        at -= ring_size;
        ring.copy_within(ring_size..ring_size + at, 0);
    }
    let short = || Error::new("copyUncompressedBlockToOutput: not enough bytes");
    while at + length >= ring_size {
        let count = ring_size - at;
        if reader.read_input(&mut ring[at..ring_size]) < count {
            return Err(short());
        }
        out.write(&ring[..ring_size])?;
        length -= count;
        at = 0;
    }
    if reader.read_input(&mut ring[at..at + length]) < length {
        return Err(short());
    }
    reader.reset()
}

/// Writes a dictionary word, transformed, at `at`: its length.
fn write_word(ring: &mut [u8], at: usize, word: usize, length: usize, transform: usize) -> usize {
    let (prefix, kind, suffix) = TRANSFORMS[transform];
    let kind = usize::from(kind);
    let skip = kind.saturating_sub(11).min(length);
    let end = if kind <= 9 { length.saturating_sub(kind) } else { length };
    let body = DICTIONARY.get(word + skip..word + end.max(skip)).unwrap_or_default();
    let mut to = at;
    for part in [prefix, body, suffix] {
        ring[to..to + part.len()].copy_from_slice(part);
        to += part.len();
    }
    let body = &mut ring[at + prefix.len()..];
    let mut i = 0;
    let end = match kind {
        10 => 1,
        11 => length,
        _ => 0,
    };
    while i < end {
        i += match body[i] {
            c if c < 0xc0 => {
                if c.is_ascii_lowercase() {
                    body[i] ^= 32;
                }
                1
            }
            c if c < 0xe0 => {
                body[i + 1] ^= 32;
                2
            }
            _ => {
                body[i + 2] ^= 5;
                3
            }
        };
    }
    to - at
}

pub(super) fn decompress_brotli(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    let mut out = Output { buffer: output(output_length)?, at: 0, kept: None };
    let backward = || Error::new("Invalid backward reference");
    let reader = &mut BitReader::new(input)?;
    let window_bits = read_window_bits(reader);
    let max_backward = (1i64 << window_bits) - 16;
    let ring_size = 1usize << window_bits;
    let mask = ring_size - 1;
    // Slack for what is written past the end before it wraps: a transformed word, a block of input.
    let mut ring = vec![0u8; ring_size + 128 + 4096 + 24];
    let mut pos = 0usize;
    let mut max_distance = 0i64;
    let mut recent = [16i64, 15, 11, 4];
    let mut recent_at = 0usize;

    loop {
        reader.read_more()?;
        let block = read_meta_block(reader)?;
        let mut left = block.length as i64;
        if pos + block.length > out.buffer.len() {
            if out.kept.is_none() {
                out.kept = Some(out.buffer.clone());
            }
            out.buffer.resize(pos + block.length, 0);
        }
        if block.metadata {
            reader.read_bits(reader.bit_pos.wrapping_neg() & 7);
            for _ in 0..left {
                reader.read_more()?;
                reader.read_bits(8);
            }
        } else if left > 0 && block.uncompressed {
            reader.bit_pos = (reader.bit_pos + 7) & !7;
            copy_uncompressed(&mut out, block.length, pos, &mut ring, ring_size, reader)?;
            pos += block.length;
        } else if left > 0 {
            let mut kinds = Vec::with_capacity(3);
            for _ in 0..3 {
                let count = read_uint8(reader) + 1;
                let mut blocks = Blocks {
                    kinds: count,
                    type_codes: vec![Code::default(); MAX_TABLE],
                    length_codes: vec![Code::default(); MAX_TABLE],
                    kind: 0,
                    recent: [0, 1],
                    recent_at: 0,
                    left: 1 << 28,
                };
                if count >= 2 {
                    read_huffman_code(count + 2, &mut blocks.type_codes, 0, reader)?;
                    read_huffman_code(BLOCK_LENGTHS.len(), &mut blocks.length_codes, 0, reader)?;
                    blocks.left = blocks.read_length(reader)?;
                    blocks.recent_at = 1;
                }
                kinds.push(blocks);
            }
            let [literals, commands, distances] = &mut kinds[..] else { return Err(backward()) };
            reader.read_more()?;
            let postfix_bits = reader.read_bits(2);
            let direct_codes = SHORT_CODES + i64::from(reader.read_bits(4) << postfix_bits);
            let distance_codes = direct_codes as usize + (48 << postfix_bits);
            let mut context_modes = Vec::with_capacity(literals.kinds);
            for _ in 0..literals.kinds {
                reader.read_more()?;
                context_modes.push(reader.read_bits(2) as usize * 2);
            }
            let (literal_trees, literal_map) = read_context_map(literals.kinds << 6, reader)?;
            let (distance_trees, distance_map) = read_context_map(distances.kinds << 2, reader)?;
            let literal_group = TreeGroup::read(256, literal_trees, reader)?;
            let command_group = TreeGroup::read(704, commands.kinds, reader)?;
            let distance_group = TreeGroup::read(distance_codes, distance_trees, reader)?;

            while left > 0 {
                reader.read_more()?;
                commands.step(reader)?;
                let command = command_group.symbol(commands.kind, reader)?;
                let mut range = command >> 6;
                let mut distance_code = 0i64;
                if range >= 2 {
                    range -= 2;
                    distance_code = -1;
                }
                let (offset, bits) = INSERT_LENGTHS[INSERT_RANGES[range] + (command >> 3 & 7)];
                let insert = offset + reader.read_bits(bits);
                let (offset, bits) = COPY_LENGTHS[COPY_RANGES[range] + (command & 7)];
                let copy = (offset + reader.read_bits(bits)) as usize;
                let mut previous = [ring[pos.wrapping_sub(1) & mask], ring[pos.wrapping_sub(2) & mask]];
                for _ in 0..insert {
                    reader.read_more()?;
                    literals.step(reader)?;
                    let mode = context_modes.get(literals.kind).copied().ok_or_else(|| Error::undefined_read("bits"))?;
                    let context = CONTEXT_LOOKUP[CONTEXT_OFFSETS[mode] + usize::from(previous[0])] | CONTEXT_LOOKUP[CONTEXT_OFFSETS[mode + 1] + usize::from(previous[1])];
                    let tree = literal_map.get((literals.kind << 6) + usize::from(context)).copied().ok_or_else(|| Error::undefined_read("bits"))?;
                    let literal = literal_group.symbol(tree.into(), reader)? as u8;
                    previous = [literal, previous[0]];
                    ring[pos & mask] = literal;
                    if pos & mask == mask {
                        out.write(&ring[..ring_size])?;
                    }
                    pos += 1;
                }
                left -= i64::from(insert);
                if left <= 0 {
                    break;
                }
                if distance_code < 0 {
                    reader.read_more()?;
                    distances.step(reader)?;
                    let tree = distance_map.get((distances.kind << 2) + if copy > 4 { 3 } else { copy - 2 }).copied().ok_or_else(|| Error::undefined_read("bits"))?;
                    distance_code = distance_group.symbol(tree.into(), reader)? as i64;
                    if distance_code >= direct_codes {
                        distance_code -= direct_codes;
                        let postfix = distance_code & ((1 << postfix_bits) - 1);
                        distance_code >>= postfix_bits;
                        let bits = (distance_code >> 1) as u32 + 1;
                        let offset = ((2 + (distance_code & 1)) << bits) - 4;
                        distance_code = direct_codes + ((offset + i64::from(reader.read_bits(bits))) << postfix_bits) + postfix;
                    }
                }
                let distance = if distance_code < SHORT_CODES {
                    recent[(recent_at + SHORT_CODE_INDEX[distance_code as usize]) & 3] + SHORT_CODE_OFFSET[distance_code as usize]
                } else {
                    distance_code - SHORT_CODES + 1
                };
                if distance < 0 {
                    return Err(Error::new("[BrotliDecompress] invalid distance"));
                }
                max_distance = if (pos as i64) < max_backward && max_distance != max_backward { pos as i64 } else { max_backward };
                if distance > max_distance {
                    let word = (distance - max_distance - 1) as usize;
                    let (Some(start), Some(bits)) = (WORD_OFFSETS.get(copy).filter(|_| copy >= 4), WORD_BITS.get(copy)) else { return Err(backward()) };
                    let transform = word >> bits;
                    if transform >= TRANSFORMS.len() {
                        return Err(backward());
                    }
                    let at = pos & mask;
                    let length = write_word(&mut ring, at, start + (word & ((1 << bits) - 1)) * copy, copy, transform);
                    pos += length;
                    left -= length as i64;
                    if at + length >= ring_size {
                        out.write(&ring[..ring_size])?;
                        ring.copy_within(ring_size..at + length, 0);
                    }
                } else {
                    if distance_code > 0 {
                        recent[recent_at & 3] = distance;
                        recent_at = recent_at.wrapping_add(1);
                    }
                    if copy as i64 > left {
                        return Err(backward());
                    }
                    for _ in 0..copy {
                        ring[pos & mask] = ring[pos.wrapping_sub(distance as usize) & mask];
                        if pos & mask == mask {
                            out.write(&ring[..ring_size])?;
                        }
                        pos += 1;
                    }
                    left -= copy as i64;
                }
            }
            pos &= 0x3fff_ffff;
        }
        if block.last {
            break;
        }
    }
    out.write(&ring[..pos & mask])?;
    Ok(out.kept.unwrap_or(out.buffer))
}
