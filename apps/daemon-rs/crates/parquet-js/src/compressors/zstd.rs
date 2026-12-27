//! Zstandard (`fzstd` 0.1.1, MIT, Arjun Barrett). Checksums are skipped, not verified.
use super::{byte, set_outside, subarray};
use rt_core::{Error, Result};
use std::rc::Rc;
use std::sync::LazyLock;

fn invalid() -> Error {
    Error::new("invalid zstd data")
}
fn eof() -> Error {
    Error::new("unexpected EOF")
}

/// Finite state entropy table: accuracy log, and per state its symbol, bits to read and next state.
#[derive(Clone)]
struct Fse {
    log: u32,
    symbols: Vec<u8>,
    bits: Vec<u8>,
    next: Vec<u16>,
}
struct Huffman {
    log: u32,
    symbols: Vec<u8>,
    bits: Vec<u8>,
}

struct Frame {
    /// Position in the frame.
    at: i64,
    last: bool,
    window: i64,
    content: i64,
    checksum: bool,
    max_block: i64,
    offsets: [i32; 3],
    huffman: Option<Rc<Huffman>>,
    tables: Option<[Rc<Fse>; 3]>,
}

/// Most significant set bit; -1 for 0.
fn msb(value: i64) -> i64 {
    63 - i64::from(value.leading_zeros())
}
fn little(data: &[u8], at: i64, count: i64) -> i32 {
    (0..count).fold(0, |value, i| value | byte(data, at + i).wrapping_shl(i as u32 * 8))
}
fn bits(data: &[u8], pos: i64, count: u32) -> i64 {
    i64::from(little(data, pos >> 3, 2) >> (pos & 7) & ((1 << count) - 1))
}

pub(super) fn decompress_zstd(data: &[u8], _output_length: i64) -> Result<Vec<u8>> {
    let mut data = data;
    let mut out = Vec::new();
    while !data.is_empty() {
        let end = if little(data, 0, 4) as u32 == 0xFD2F_B528 {
            decompress_frame(data, &mut out)?
        } else if little(data, 0, 4) as u32 >> 4 == 0x184_D2A5 {
            i64::from(little(data, 4, 4) as u32) + 8
        } else {
            return Err(invalid());
        };
        data = &data[subarray(data.len(), end, i64::MAX)];
    }
    Ok(out)
}

fn frame_header(data: &[u8]) -> Result<Frame> {
    let flags = byte(data, 4);
    let single_segment = flags >> 5 & 1 != 0;
    if flags & 8 != 0 {
        return Err(invalid());
    }
    let mut at = 6 - i64::from(single_segment);
    at += match flags & 3 {
        3 => 4,
        n => i64::from(n),
    };
    let size_flag = flags >> 6;
    let size_bytes = if size_flag != 0 { 1 << size_flag } else { i64::from(single_segment) };
    let content = i64::from(little(data, at, size_bytes)) + if size_flag == 1 { 256 } else { 0 };
    let mut window = content;
    if !single_segment {
        let descriptor = byte(data, 5);
        let base = 1i32.wrapping_shl(10 + (descriptor as u32 >> 3));
        window = i64::from(base) + i64::from(base >> 3) * i64::from(descriptor & 7);
    }
    if window > 2_145_386_496 {
        return Err(Error::new("window size too large (>2046MB)"));
    }
    let size = if content != 0 { content } else { window };
    if size + 12 < 0 || window < 0 {
        return Err(crate::reader::bad_length(size + 12));
    }
    Ok(Frame {
        at: at + size_bytes,
        last: false,
        window,
        content,
        checksum: flags >> 2 & 1 != 0,
        max_block: window.min(131_072),
        offsets: [1, 4, 8],
        huffman: None,
        tables: None,
    })
}

/// Appends the frame's content to `out`; where the frame ends.
fn decompress_frame(data: &[u8], out: &mut Vec<u8>) -> Result<i64> {
    let mut frame = frame_header(data)?;
    let start = out.len();
    // A declared size is the buffer: what does not fill it stays zero, and nothing is written past it.
    let sized = frame.content != 0 || frame.window == 0;
    if sized {
        out.resize(start + frame.content as usize, 0);
        let mut at = 0i64;
        // Before its first bytes the first block sees the end of its own window; later ones see nothing.
        let mut wrap = frame.window;
        while !frame.last {
            let (history, rest) = out[start..].split_at_mut(at.min(frame.content) as usize);
            let block = block_header(data, &mut frame)?;
            at += match block {
                Block::Run(value, size) => {
                    let end = size.min(rest.len());
                    rest[..end].fill(value);
                    size as i64
                }
                Block::Raw(raw) => {
                    rest.get_mut(..raw.len()).ok_or_else(set_outside)?.copy_from_slice(raw);
                    raw.len() as i64
                }
                Block::Compressed(end) => {
                    let size = rest.len().min(frame.max_block as usize);
                    let (_, written) = compressed_block(data, end, &mut frame, &mut rest[..size], &|back| history.len().checked_sub(back).and_then(|i| history.get(i)).copied(), Some(wrap))?;
                    written
                }
            };
            wrap = i64::MIN;
        }
    } else {
        while !frame.last {
            let done = out.len() - start;
            let window = frame.window as usize;
            match block_header(data, &mut frame)? {
                Block::Run(value, size) => {
                    if size > window {
                        return Err(set_outside());
                    }
                    out.resize(out.len() + size, value);
                }
                Block::Raw(raw) => {
                    if raw.len() > window {
                        return Err(set_outside());
                    }
                    out.extend_from_slice(raw);
                }
                Block::Compressed(end) => {
                    let mut block = vec![0; frame.max_block as usize];
                    let history = |back: usize| out.len().checked_sub(back).filter(|_| back <= done && back <= window).and_then(|i| out.get(i)).copied();
                    let (from, written) = compressed_block(data, end, &mut frame, &mut block, &history, None)?;
                    let written = subarray(block.len(), from, from.saturating_add(written));
                    out.extend_from_slice(&block[written]);
                }
            }
        }
    }
    Ok(frame.at + if frame.checksum { 4 } else { 0 })
}

enum Block<'d> {
    Run(u8, usize),
    Raw(&'d [u8]),
    /// Ends there.
    Compressed(i64),
}
fn block_header<'d>(data: &'d [u8], frame: &mut Frame) -> Result<Block<'d>> {
    let header = little(data, frame.at, 3);
    frame.last = header & 1 != 0;
    let size = i64::from(header >> 3);
    let from = frame.at + 3;
    let length = data.len() as i64;
    let kind = header >> 1 & 3;
    if kind == 1 {
        if from >= length {
            return Err(eof());
        }
        frame.at = from + 1;
        return Ok(Block::Run(byte(data, from) as u8, size as usize));
    }
    if from + size > length {
        return Err(eof());
    }
    match kind {
        0 => {
            frame.at = from + size;
            Ok(Block::Raw(&data[from as usize..(from + size) as usize]))
        }
        2 => Ok(Block::Compressed(from + size)),
        _ => Err(Error::new("invalid block type")),
    }
}

/// Decodes the block that ends at `end` into `buffer`: where its bytes start there, and how many they are.
/// `history(n)` is the byte `n` before the block's first; `in_place` is set when `buffer` is the output itself,
/// to where the bytes before the output are read instead.
fn compressed_block(data: &[u8], end: i64, frame: &mut Frame, buffer: &mut [u8], history: &dyn Fn(usize) -> Option<u8>, in_place: Option<i64>) -> Result<(i64, i64)> {
    let mut at = frame.at + 3;
    let first = byte(data, at);
    let (literal_kind, format) = (first & 3, first >> 2 & 3);
    let mut literals = i64::from(first >> 4);
    let mut compressed = 0i64;
    let mut next = |at: &mut i64| {
        *at += 1;
        i64::from(byte(data, *at))
    };
    if literal_kind < 2 {
        if format & 1 != 0 {
            literals |= next(&mut at) << 4;
            if format & 2 != 0 {
                literals |= next(&mut at) << 12;
            }
        } else {
            literals = i64::from(first >> 3);
        }
    } else {
        let second = next(&mut at);
        match format {
            0 | 1 => {
                literals |= (second & 63) << 4;
                compressed = second >> 6 | next(&mut at) << 2;
            }
            2 => {
                let third = next(&mut at);
                literals |= second << 4 | (third & 3) << 12;
                compressed = third >> 2 | next(&mut at) << 6;
            }
            _ => {
                let third = next(&mut at);
                literals |= second << 4 | (third & 63) << 12;
                compressed = third >> 6 | next(&mut at) << 2;
                compressed |= next(&mut at) << 10;
            }
        }
    }
    at += 1;
    // The literals wait at the end of the buffer: output never catches up with those not used yet.
    let mut pending = buffer.len() as i64 - literals;
    match literal_kind {
        0 => {
            let from = &data[subarray(data.len(), at, at + literals)];
            at += literals;
            let to = usize::try_from(pending).map_err(|_| set_outside())?;
            buffer.get_mut(to..to + from.len()).ok_or_else(set_outside)?.copy_from_slice(from);
        }
        1 => {
            let range = subarray(buffer.len(), pending, i64::MAX);
            buffer[range].fill(byte(data, at) as u8);
            at += 1;
        }
        _ => {
            let table = if literal_kind == 2 {
                let before = at;
                let table = Rc::new(read_huffman(data, &mut at)?);
                compressed += before - at;
                frame.huffman = Some(table.clone());
                table
            } else {
                frame.huffman.clone().ok_or_else(invalid)?
            };
            let source = &data[subarray(data.len(), at, at + compressed)];
            at += compressed;
            let range = subarray(buffer.len(), pending, i64::MAX);
            let target = &mut buffer[range];
            if format != 0 { huffman_streams(source, target, &table)? } else { huffman_stream(source, target, &table)? }
        }
    }

    let mut sequences = i64::from(byte(data, at));
    at += 1;
    if sequences == 0 {
        frame.at = end;
        if in_place.is_some() && pending != 0 {
            for i in 0..literals {
                let value = usize::try_from(pending + i).ok().and_then(|i| buffer.get(i)).copied().unwrap_or(0);
                if let Some(to) = buffer.get_mut(i as usize) {
                    *to = value;
                }
            }
        }
        return Ok((if in_place.is_some() { 0 } else { pending }, if in_place.is_some() { literals } else { i64::from(i32::MAX) }));
    }
    if sequences == 255 {
        sequences = i64::from(little(data, at, 2)) + 0x7F00;
        at += 2;
    } else if sequences > 127 {
        sequences = (sequences - 128) << 8 | i64::from(byte(data, at));
        at += 1;
    }
    let modes = byte(data, at);
    at += 1;
    if modes & 3 != 0 {
        return Err(invalid());
    }
    // Match lengths, offsets, literal lengths.
    let mut tables = DEFAULT_TABLES.with(Clone::clone);
    for i in (0..3).rev() {
        match modes >> (i * 2 + 2) & 3 {
            1 => {
                tables[i] = Rc::new(Fse { log: 0, symbols: vec![byte(data, at) as u8], bits: vec![0], next: vec![0] });
                at += 1;
            }
            2 => tables[i] = Rc::new(read_fse(data, &mut at, 9 - (i as i64 & 1))?),
            3 => tables[i] = frame.tables.as_ref().ok_or_else(invalid)?[i].clone(),
            _ => {}
        }
    }
    let [match_table, offset_table, literal_table] = &tables;
    let last = byte(data, end - 1);
    if last == 0 {
        return Err(invalid());
    }
    let mut pos = end * 8 - 8 + msb(last.into()) - i64::from(literal_table.log);
    let mut literal_state = bits(data, pos, literal_table.log) as usize;
    pos -= i64::from(offset_table.log);
    let mut offset_state = bits(data, pos, offset_table.log) as usize;
    pos -= i64::from(match_table.log);
    let mut match_state = bits(data, pos, match_table.log) as usize;
    let lengths = &*LENGTHS;
    let mut written = 0i64;
    let cell = |table: &Fse, state: usize| match (table.symbols.get(state), table.bits.get(state), table.next.get(state)) {
        (Some(symbol), Some(bits), Some(next)) => Ok((usize::from(*symbol), u32::from(*bits), usize::from(*next))),
        _ => Err(invalid()),
    };
    for _ in 0..sequences {
        let (literal_code, literal_bits, literal_next) = cell(literal_table, literal_state)?;
        let (match_code, match_bits, match_next) = cell(match_table, match_state)?;
        let (offset_code, offset_bits, offset_next) = cell(offset_table, offset_state)?;
        // A shift by more than 31 wraps, in JS as here.
        let power = 1i32.wrapping_shl(offset_code as u32);
        pos -= offset_code as i64;
        let mut offset = i64::from(power) + i64::from((little(data, pos >> 3, 4) as u32 >> (pos & 7)) as i32 & power.wrapping_sub(1));
        let mut extra = |code_bits: u32| {
            pos -= i64::from(code_bits);
            i64::from(little(data, pos >> 3, 4) as u32 >> (pos & 7)) & ((1i64 << code_bits) - 1)
        };
        let (Some((match_base, match_extra)), Some((literal_base, literal_extra))) = (lengths.matches.get(match_code), lengths.literals.get(literal_code)) else {
            return Err(invalid());
        };
        let mut match_length = match_base + extra(*match_extra);
        let literal_length = literal_base + extra(*literal_extra);
        literal_state = literal_next + extra(literal_bits) as usize;
        match_state = match_next + extra(match_bits) as usize;
        offset_state = offset_next + extra(offset_bits) as usize;
        let recent = &mut frame.offsets;
        if offset > 3 {
            offset -= 3;
            *recent = [offset as i32, recent[0], recent[1]];
        } else {
            let index = offset - i64::from(literal_length != 0);
            if index == 0 {
                offset = recent[0].into();
            } else {
                offset = if index == 3 { i64::from(recent[0]) - 1 } else { recent.get(index as usize).copied().unwrap_or(0).into() };
                if index > 1 {
                    recent[2] = recent[1];
                }
                recent[1] = recent[0];
                recent[0] = offset as i32;
            }
        }
        copy_within(buffer, written, pending, literal_length);
        written += literal_length;
        pending += literal_length;
        let mut from = written - offset;
        if from < 0 {
            let length = (-from).min(match_length);
            for i in 0..length {
                let back = -from - i;
                let wrapped = || buffer.get(usize::try_from(in_place?.checked_sub(back)?).ok()?).copied();
                let value = history(back as usize).or_else(wrapped).unwrap_or(0);
                if let Some(to) = buffer.get_mut((written + i) as usize) {
                    *to = value;
                }
            }
            written += length;
            match_length -= length;
            from = 0;
        }
        copy_within(buffer, written, from, match_length);
        written += match_length;
    }
    if written != pending {
        let rest = (buffer.len() as i64 - pending).max(0);
        copy_within(buffer, written, pending, rest);
        written += rest;
    } else {
        written = buffer.len() as i64;
    }
    frame.tables = Some(tables);
    frame.at = end;
    Ok((0, written))
}

/// Copies forward a byte at a time, so a run repeats itself; outside the buffer reads as 0 and is not written.
fn copy_within(buffer: &mut [u8], to: i64, from: i64, length: i64) {
    let size = buffer.len() as i64;
    if to >= 0 && from >= 0 && to + length <= size && from + length <= size && (from >= to || from + length <= to) {
        buffer.copy_within(from as usize..(from + length) as usize, to as usize);
        return;
    }
    for i in 0..length {
        let value = usize::try_from(from + i).ok().and_then(|i| buffer.get(i)).copied().unwrap_or(0);
        if to + i >= size {
            return;
        }
        if let Some(slot) = usize::try_from(to + i).ok().and_then(|i| buffer.get_mut(i)) {
            *slot = value;
        }
    }
}

fn read_fse(data: &[u8], at: &mut i64, max_log: i64) -> Result<Fse> {
    let mut pos = *at * 8 + 4;
    let log = i64::from(byte(data, *at) & 15) + 5;
    if log > max_log {
        return Err(Error::new("FSE accuracy too high"));
    }
    let size = 1i64 << log;
    let (mut remaining, mut symbol, mut high) = (size, -1i64, size);
    let mut counts = [0i64; 256];
    let mut symbols = vec![0u8; size as usize];
    while symbol < 255 && remaining > 0 {
        let width = msb(remaining + 1);
        let mask = (1i64 << (width + 1)) - 1;
        let mut value = i64::from(little(data, pos >> 3, 3) >> (pos & 7)) & mask;
        let low_mask = (1i64 << width) - 1;
        let threshold = mask - remaining - 1;
        if value & low_mask < threshold {
            pos += width;
            value &= low_mask;
        } else {
            pos += width + 1;
            if value > low_mask {
                value -= threshold;
            }
        }
        value -= 1;
        symbol += 1;
        if let Some(count) = counts.get_mut(symbol as usize) {
            *count = value;
        }
        if value == -1 {
            remaining -= 1;
            high -= 1;
            if let Some(slot) = usize::try_from(high).ok().and_then(|i| symbols.get_mut(i)) {
                *slot = symbol as u8;
            }
        } else {
            remaining -= value;
        }
        if value == 0 {
            loop {
                let repeat = bits(data, pos, 2);
                pos += 2;
                symbol += repeat;
                if repeat != 3 {
                    break;
                }
            }
        }
    }
    if symbol > 255 || remaining != 0 {
        return Err(invalid());
    }
    let step = (size >> 1) + (size >> 3) + 3;
    let mut position = 0i64;
    for (symbol, count) in counts.iter_mut().enumerate().take(symbol as usize + 1) {
        if *count < 1 {
            *count = -*count;
            continue;
        }
        if high <= 0 {
            return Err(invalid());
        }
        for _ in 0..*count {
            symbols[position as usize] = symbol as u8;
            loop {
                position = (position + step) & (size - 1);
                if position < high {
                    break;
                }
            }
        }
    }
    if position != 0 {
        return Err(invalid());
    }
    let (mut bits, mut next) = (Vec::with_capacity(size as usize), Vec::with_capacity(size as usize));
    for symbol in &symbols {
        let count = &mut counts[usize::from(*symbol)];
        let state = *count;
        *count += 1;
        let width = log - msb(state);
        bits.push(width as u8);
        next.push(((state << width) - size) as u16);
    }
    *at = (pos + 7) >> 3;
    Ok(Fse { log: log as u32, symbols, bits, next })
}

fn read_huffman(data: &[u8], at: &mut i64) -> Result<Huffman> {
    let mut weights = Vec::new();
    let header = i64::from(byte(data, *at));
    if header < 128 {
        let mut table_end = *at + 1;
        let table = read_fse(data, &mut table_end, 6)?;
        let first = table_end * 8;
        *at += header;
        let last = byte(data, *at);
        if last == 0 {
            return Err(invalid());
        }
        *at += 1;
        let mut pos = *at * 8 - 8 + msb(last.into());
        let mut states = [0usize; 2];
        let mut widths = [table.log; 2];
        'read: loop {
            for i in 0..2 {
                pos -= i64::from(widths[i]);
                if pos < first {
                    break 'read;
                }
                states[i] += bits(data, pos, widths[i]) as usize;
                weights.push(table.symbols.get(states[i]).copied().unwrap_or(0));
            }
            for i in 0..2 {
                widths[i] = table.bits.get(states[i]).copied().map_or(0, u32::from);
                states[i] = table.next.get(states[i]).copied().map_or(0, usize::from);
            }
            if weights.len() > 255 {
                return Err(invalid());
            }
        }
        if weights.len() > 255 {
            return Err(invalid());
        }
    } else {
        let count = header - 127;
        for i in 0..(count + 1) / 2 {
            let pair = byte(data, *at + 1 + i) as u8;
            weights.extend([pair >> 4, pair & 15]);
        }
        *at += (count + 1) / 2 + 1;
        weights.truncate(count as usize);
    }
    let mut sum = 0i64;
    for weight in &weights {
        if *weight > 11 {
            return Err(invalid());
        }
        sum += if *weight != 0 { 1 << (weight - 1) } else { 0 };
    }
    let log = msb(sum) + 1;
    let size = 1i64 << log;
    let rest = size - sum;
    if rest & (rest - 1) != 0 || log > 11 {
        return Err(invalid());
    }
    weights.push(msb(rest) as u8 + 1);
    // Weight to code length.
    let lengths: Vec<i64> = weights.iter().map(|w| if *w != 0 { log + 1 - i64::from(*w) } else { 0 }).collect();
    let mut bits = vec![0u8; size as usize];
    let mut next = [0i64; 13];
    for length in (1..=log).rev() {
        let from = next[length as usize];
        let count = lengths.iter().filter(|l| **l == length).count() as i64;
        let to = from + (count << (log - length));
        next[length as usize - 1] = to;
        bits.get_mut(from as usize..to as usize).ok_or_else(invalid)?.fill(length as u8);
    }
    if next[0] != size {
        return Err(invalid());
    }
    let mut symbols = vec![0u8; size as usize];
    for (symbol, length) in lengths.iter().enumerate().filter(|(_, l)| **l != 0) {
        let from = next[*length as usize];
        let to = from + (1 << (log - length));
        next[*length as usize] = to;
        symbols[from as usize..to as usize].fill(symbol as u8);
    }
    Ok(Huffman { log: log as u32, symbols, bits })
}

fn huffman_stream(data: &[u8], out: &mut [u8], table: &Huffman) -> Result<()> {
    let length = data.len() as i64;
    let last = byte(data, length - 1);
    if last == 0 {
        return Err(invalid());
    }
    let log = i64::from(table.log);
    let mask = (1usize << log) - 1;
    let mut width = log;
    let mut pos = length * 8 - 8 + msb(last.into()) - width;
    let mut state = 0usize;
    let mut written = 0;
    while pos > -log && written <= out.len() {
        let value = little(data, pos >> 3, 3) >> (pos & 7);
        state = (state << width | value as usize) & mask;
        if let Some(to) = out.get_mut(written) {
            *to = table.symbols[state];
        }
        written += 1;
        width = table.bits[state].into();
        pos -= width;
    }
    if pos != -log || written != out.len() { Err(invalid()) } else { Ok(()) }
}
fn huffman_streams(data: &[u8], out: &mut [u8], table: &Huffman) -> Result<()> {
    let quarter = out.len().div_ceil(4);
    let mut at = 6;
    let mut rest = out;
    for i in 0..3 {
        let size = i64::from(little(data, i * 2, 2));
        let (part, after) = rest.split_at_mut(quarter.min(rest.len()));
        rest = after;
        huffman_stream(&data[subarray(data.len(), at, at + size)], part, table)?;
        at += size;
    }
    huffman_stream(&data[subarray(data.len(), at, i64::MAX)], rest, table)
}

struct Lengths {
    literals: Vec<(i64, u32)>,
    matches: Vec<(i64, u32)>,
}
static LENGTHS: LazyLock<Lengths> = LazyLock::new(|| {
    let bases = |runs: &[(usize, u32)], mut base: i64| {
        let mut all = Vec::new();
        for bits in runs.iter().flat_map(|(count, bits)| std::iter::repeat_n(*bits, *count)) {
            all.push((base, bits));
            base += 1 << bits;
        }
        all
    };
    Lengths {
        literals: bases(&[(16, 0), (4, 1), (2, 2), (2, 3), (1, 4), (1, 6), (1, 7), (1, 8), (1, 9), (1, 10), (1, 11), (1, 12), (1, 13), (1, 14), (1, 15), (1, 16)], 0),
        matches: bases(&[(32, 0), (4, 1), (2, 2), (2, 3), (2, 4), (1, 5), (1, 7), (1, 8), (1, 9), (1, 10), (1, 11), (1, 12), (1, 13), (1, 14), (1, 15), (1, 16)], 3),
    }
});
thread_local!(static DEFAULT_TABLES: [Rc<Fse>; 3] = [
    &[33u8, 20, 196, 24, 99, 140, 33, 132, 16, 66, 8, 33, 132, 16, 66, 8, 33, 68, 68, 68, 68, 68, 68, 68, 68, 36, 9][..],
    &[32, 132, 16, 66, 102, 70, 68, 68, 68, 68, 36, 73, 2],
    &[81, 16, 99, 140, 49, 198, 24, 99, 12, 33, 196, 24, 99, 102, 102, 134, 70, 146, 4],
].map(|table| Rc::new(read_fse(table, &mut 0, 6).unwrap_or(Fse { log: 0, symbols: Vec::new(), bits: Vec::new(), next: Vec::new() }))));
