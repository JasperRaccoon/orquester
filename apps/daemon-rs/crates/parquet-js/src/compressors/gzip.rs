//! Gzip, or bare deflate (`gzip.js`, after fflate). Neither checksum nor size is verified, and output past the
//! page's length is dropped, as the original does.
use super::{byte, output, set_outside};
use rt_core::{Error, Result};
use std::sync::LazyLock;

const CODE_LENGTH_ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
const LENGTH_EXTRA_BITS: [u32; 32] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0, 0, 0, 0];
const DISTANCE_EXTRA_BITS: [u32; 32] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13, 0, 0];

struct Tables {
    length_base: [i64; 31],
    distance_base: [i64; 31],
    reverse: Vec<u16>,
}
static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let base = |extra: &[u32; 32], start: i64| {
        let mut base = [0i64; 31];
        let mut at = start;
        for i in 0..31 {
            at += if i == 0 { 1 } else { 1 << extra[i - 1] };
            base[i] = at & 0xffff;
        }
        base
    };
    let mut length_base = base(&LENGTH_EXTRA_BITS, 2);
    length_base[28] = 258;
    Tables { length_base, distance_base: base(&DISTANCE_EXTRA_BITS, 0), reverse: (0..32768u16).map(|i| i.reverse_bits() >> 1).collect() }
});
static FIXED: LazyLock<(Vec<u16>, Vec<u16>)> = LazyLock::new(|| {
    let mut lengths = [8u8; 288];
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    (huffman_map(&lengths, 9), huffman_map(&[5; 32], 5))
});

/// Code to `symbol << 4 | length`, for every `max_bits` bits of input.
fn huffman_map(lengths: &[u8], max_bits: u32) -> Vec<u16> {
    let mut counts = [0u16; 16];
    for length in lengths.iter().filter(|l| **l != 0) {
        counts[usize::from(*length) & 15] += 1;
    }
    let mut next = [0u16; 16];
    for i in 1..max_bits as usize {
        next[i] = next[i - 1].wrapping_add(counts[i]) << 1;
    }
    let mut map = vec![0u16; 1 << max_bits];
    for (symbol, &length) in lengths.iter().enumerate().filter(|(_, l)| **l != 0) {
        let value = (symbol << 4) as u16 | u16::from(length);
        let free = max_bits - u32::from(length);
        let code = &mut next[usize::from(length) - 1];
        let start = usize::from(*code) << free;
        *code = code.wrapping_add(1);
        for i in start..=(start | ((1 << free) - 1)) {
            // An over-full code runs off the table, which reads as 0.
            let reversed = TABLES.reverse.get(i).copied().unwrap_or(0) >> (15 - max_bits);
            map[usize::from(reversed)] = value;
        }
    }
    map
}

fn bits(input: &[u8], pos: i64, mask: i32) -> i32 {
    let at = pos >> 3;
    (byte(input, at) | byte(input, at + 1) << 8) >> (pos & 7) & mask
}
fn bits16(input: &[u8], pos: i64) -> i32 {
    let at = pos >> 3;
    (byte(input, at) | byte(input, at + 1) << 8 | byte(input, at + 2) << 16) >> (pos & 7)
}

/// Where the deflate data starts: 0 without a gzip header.
fn gzip_start(input: &[u8], start: i64) -> i64 {
    if byte(input, start) != 31 || byte(input, start + 1) != 139 || byte(input, start + 2) != 8 {
        return 0;
    }
    let flag = byte(input, start + 3);
    let mut i = start + 10;
    if flag & 4 != 0 {
        i += i64::from(byte(input, i + 10) | byte(input, i + 11) << 8) + 2;
    }
    let mut strings = (flag >> 3 & 1) + (flag >> 4 & 1);
    while strings > 0 {
        strings -= i32::from(byte(input, i) == 0);
        i += 1;
    }
    i + i64::from(flag & 2)
}

pub(super) fn decompress_gzip(input: &[u8], output_length: i64) -> Result<Vec<u8>> {
    let mut out = output(output_length)?;
    let (mut member, mut at) = (0i64, 0usize);
    loop {
        let before = (member, at);
        if !gunzip_member(input, &mut out, &mut member, &mut at)? || at >= out.len() {
            return Ok(out);
        }
        if (member, at) == before {
            return Err(crate::reader::too_deep());
        }
    }
}

/// One gzip member from `member` on, which moves to the next. `false`: there was none.
fn gunzip_member(input: &[u8], out: &mut [u8], member: &mut i64, at: &mut usize) -> Result<bool> {
    let eof = || Error::new("unexpected EOF");
    let size = input.len() as i64;
    if *member == size {
        return Ok(false);
    }
    let payload = gzip_start(input, *member);
    if payload == size - 8 {
        return Ok(false);
    }
    if payload > size - 8 {
        return Err(eof());
    }
    let tables = &*TABLES;
    let mut pos = payload * 8;
    let total = size * 8;
    loop {
        let last = bits(input, pos, 1) != 0;
        let kind = bits(input, pos + 1, 3);
        pos += 3;
        let dynamic;
        let (length_map, length_bits, distance_map, distance_bits) = match kind {
            0 => {
                let from = (pos + 7) / 8 + 4;
                let length = i64::from(byte(input, from - 4) | byte(input, from - 3) << 8);
                let to = from + length;
                if to > size {
                    return Err(eof());
                }
                let length = length as usize;
                let target = at.checked_add(length).and_then(|end| out.get_mut(*at..end)).ok_or_else(set_outside)?;
                target.copy_from_slice(&input[from as usize..to as usize]);
                *at += length;
                pos = to * 8;
                if last {
                    break;
                }
                continue;
            }
            1 => (&FIXED.0, 9, &FIXED.1, 5),
            2 => {
                dynamic = read_trees(input, &mut pos)?;
                (&dynamic.0, dynamic.1, &dynamic.2, dynamic.3)
            }
            _ => return Err(Error::new("invalid block type")),
        };
        if pos > total {
            return Err(eof());
        }
        let (length_mask, distance_mask) = ((1 << length_bits) - 1, (1 << distance_bits) - 1);
        loop {
            let code = length_map[(bits16(input, pos) & length_mask) as usize];
            let symbol = usize::from(code >> 4);
            pos += i64::from(code & 15);
            if pos > total {
                return Err(eof());
            }
            if code == 0 {
                return Err(Error::new("invalid length/literal"));
            }
            if symbol < 256 {
                if let Some(to) = out.get_mut(*at) {
                    *to = symbol as u8;
                }
                *at += 1;
                continue;
            }
            if symbol == 256 {
                break;
            }
            let mut length = symbol - 254;
            if symbol > 264 {
                let index = symbol - 257;
                let extra = LENGTH_EXTRA_BITS[index];
                length = (i64::from(bits(input, pos, (1 << extra) - 1)) + tables.length_base[index]) as usize;
                pos += i64::from(extra);
            }
            let code = distance_map[(bits16(input, pos) & distance_mask) as usize];
            if code == 0 {
                return Err(Error::new("invalid distance"));
            }
            let symbol = usize::from(code >> 4);
            pos += i64::from(code & 15);
            let base = tables.distance_base.get(symbol).copied();
            let mut distance = base.unwrap_or(0);
            if symbol > 3 {
                let extra = DISTANCE_EXTRA_BITS[symbol];
                distance += i64::from(bits16(input, pos) & ((1 << extra) - 1));
                pos += i64::from(extra);
            }
            if pos > total {
                return Err(eof());
            }
            if base.is_some() && (*at as i64) < distance {
                return Err(Error::new("unexpected dictionary case"));
            }
            for to in *at..*at + length {
                // Symbol 31 has no distance: zeros, in JS.
                let from = base.and_then(|_| out.get(to - distance as usize)).copied().unwrap_or(0);
                if let Some(to) = out.get_mut(to) {
                    *to = from;
                }
            }
            *at += length;
        }
        if last {
            break;
        }
    }
    *member = (pos + 7) / 8 + 8;
    Ok(true)
}

type Trees = (Vec<u16>, u32, Vec<u16>, u32);
fn read_trees(input: &[u8], pos: &mut i64) -> Result<Trees> {
    let mut take = |count: i64| {
        let value = bits(input, *pos, (1 << count) - 1);
        *pos += count;
        value as usize
    };
    let literals = take(5) + 257;
    let total = literals + take(5) + 1;
    let code_lengths = take(4) + 4;
    let mut code_tree = [0u8; 19];
    for slot in &CODE_LENGTH_ORDER[..code_lengths] {
        code_tree[*slot] = take(3) as u8;
    }
    let max = |tree: &[u8]| u32::from(tree.iter().copied().max().unwrap_or(0));
    let code_bits = max(&code_tree);
    let code_map = huffman_map(&code_tree, code_bits);
    let mut tree = vec![0u8; total];
    let mut i = 0;
    while i < total {
        let code = code_map[bits(input, *pos, (1 << code_bits) - 1) as usize];
        // No such code, over and over: JS stores zeros without reading on.
        *pos += i64::from(code & 15);
        let mut take = |count: i64| {
            let value = bits(input, *pos, (1 << count) - 1);
            *pos += count;
            value as usize
        };
        let (value, repeat) = match code >> 4 {
            16 => (if i > 0 { tree[i - 1] } else { 0 }, 3 + take(2)),
            17 => (0, 3 + take(3)),
            18 => (0, 11 + take(7)),
            symbol => (symbol as u8, 1),
        };
        tree[i..(i + repeat).min(total)].fill(value);
        i += repeat;
    }
    let (length_tree, distance_tree) = tree.split_at(literals);
    let (length_bits, distance_bits) = (max(length_tree), max(distance_tree));
    Ok((huffman_map(length_tree, length_bits), length_bits, huffman_map(distance_tree, distance_bits), distance_bits))
}
