//! Small, bounded RFC 1950/1951 reader used by XBCH extraction.
//!
//! The project deliberately keeps `x2x-shader` dependency-free apart from
//! `thiserror`, so a shader package must not change the workspace lockfile.
//! This reader handles stored, fixed-Huffman and dynamic-Huffman blocks and
//! validates the zlib wrapper and Adler-32. It is not a general-purpose
//! compression API: it refuses dictionaries, trailing bytes and output past a
//! caller-declared bound.

#[derive(Clone, Copy)]
struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
    word: u32,
    left: u8,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            at: 0,
            word: 0,
            left: 0,
        }
    }

    fn read(&mut self, count: u8) -> Option<u32> {
        while self.left < count {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            self.word |= u32::from(byte) << self.left;
            self.left += 8;
        }
        let value = self.word & ((1u32 << count) - 1);
        self.word >>= count;
        self.left -= count;
        Some(value)
    }

    fn align(&mut self) {
        self.word = 0;
        self.left = 0;
    }
}

#[derive(Clone, Copy)]
struct Huffman {
    /// First canonical code of each length; symbols are in canonical order.
    first: [u32; 16],
    count: [u16; 16],
    symbols: [u16; 320],
    used: u16,
}

impl Huffman {
    fn empty() -> Self {
        Self {
            first: [0; 16],
            count: [0; 16],
            symbols: [0; 320],
            used: 0,
        }
    }

    fn from_lengths(lengths: &[u8], max_symbols: usize) -> Option<Self> {
        let mut h = Self::empty();
        if lengths.len() > max_symbols || lengths.len() > h.symbols.len() {
            return None;
        }
        for &length in lengths {
            if length > 15 {
                return None;
            }
            h.count[usize::from(length)] += 1;
        }
        h.count[0] = 0;
        let mut left = 1i32;
        let mut code = 0u32;
        for bits in 1..=15 {
            code = (code + u32::from(h.count[bits - 1])) << 1;
            left = (left << 1) - i32::from(h.count[bits]);
            if left < 0 {
                return None;
            }
            h.first[bits] = code;
        }
        // One incomplete code of length one is the permitted degenerate tree.
        if left != 0 && !(left == 1 && h.count[1] == 1 && lengths.len() == 1) {
            return None;
        }
        let mut next = h.first;
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let bits = usize::from(length);
            let rank = next[bits] - h.first[bits];
            let before: usize = h.count[1..bits].iter().map(|&n| usize::from(n)).sum();
            h.symbols[before + rank as usize] = symbol as u16;
            next[bits] += 1;
            h.used += 1;
        }
        Some(h)
    }

    fn symbol(&self, bits: &mut Bits<'_>) -> Option<u16> {
        let mut code = 0u32;
        for length in 1..=15 {
            code = (code << 1) | bits.read(1)?;
            let Some(rank) = code.checked_sub(self.first[length]) else {
                continue;
            };
            if rank < u32::from(self.count[length]) {
                let before: u16 = self.count[1..length].iter().copied().sum();
                return self
                    .symbols
                    .get(usize::from(before) + rank as usize)
                    .copied();
            }
        }
        None
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

pub(crate) fn zlib_exact(source: &[u8], expected: usize) -> Option<Vec<u8>> {
    let (header, compressed) = source.split_first_chunk::<2>()?;
    let cmf = u32::from(header[0]);
    let flags = u32::from(header[1]);
    if cmf & 0x0f != 8 || cmf >> 4 > 7 || (cmf << 8 | flags) % 31 != 0 || flags & 0x20 != 0 {
        return None;
    }
    let mut bits = Bits::new(compressed);
    let mut out = Vec::new();
    loop {
        let final_block = bits.read(1)? != 0;
        let kind = bits.read(2)?;
        match kind {
            0 => {
                bits.align();
                let len_bytes = compressed.get(bits.at..bits.at + 2)?;
                let nlen_bytes = compressed.get(bits.at + 2..bits.at + 4)?;
                let len = u16::from_le_bytes(len_bytes.try_into().ok()?);
                let nlen = u16::from_le_bytes(nlen_bytes.try_into().ok()?);
                bits.at += 4;
                if len != !nlen {
                    return None;
                }
                let end = bits.at.checked_add(usize::from(len))?;
                let chunk = compressed.get(bits.at..end)?;
                append_bounded(&mut out, chunk, expected)?;
                bits.at = end;
            }
            1 => {
                let (lit, dist) = fixed_trees()?;
                compressed_block(&mut bits, &lit, &dist, &mut out, expected)?;
            }
            2 => {
                let (lit, dist) = dynamic_trees(&mut bits)?;
                compressed_block(&mut bits, &lit, &dist, &mut out, expected)?;
            }
            _ => return None,
        }
        if final_block {
            break;
        }
    }
    bits.align();
    let adler_at = bits.at;
    let adler = u32::from_be_bytes(compressed.get(adler_at..adler_at + 4)?.try_into().ok()?);
    if adler_at + 4 != compressed.len() || adler != adler32(&out) || out.len() != expected {
        return None;
    }
    Some(out)
}

fn append_bounded(out: &mut Vec<u8>, chunk: &[u8], expected: usize) -> Option<()> {
    let end = out.len().checked_add(chunk.len())?;
    if end > expected {
        return None;
    }
    out.extend_from_slice(chunk);
    Some(())
}

fn compressed_block(
    bits: &mut Bits<'_>,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    expected: usize,
) -> Option<()> {
    loop {
        match lit.symbol(bits)? {
            symbol @ 0..=255 => append_bounded(out, &[symbol as u8], expected)?,
            256 => return Some(()),
            symbol @ 257..=285 => {
                let index = usize::from(symbol) - 257;
                let length =
                    usize::from(LENGTH_BASE[index]) + bits.read(LENGTH_EXTRA[index])? as usize;
                let distance_symbol = dist.symbol(bits)?;
                if distance_symbol >= 30 {
                    return None;
                }
                let di = usize::from(distance_symbol);
                let distance = usize::from(DIST_BASE[di]) + bits.read(DIST_EXTRA[di])? as usize;
                if distance == 0 || distance > out.len() || out.len() + length > expected {
                    return None;
                }
                for _ in 0..length {
                    let byte = out[out.len() - distance];
                    out.push(byte);
                }
            }
            _ => return None,
        }
    }
}

fn fixed_trees() -> Option<(Huffman, Huffman)> {
    let mut lit_lengths = [0u8; 288];
    lit_lengths[..144].fill(8);
    lit_lengths[144..256].fill(9);
    lit_lengths[256..280].fill(7);
    lit_lengths[280..].fill(8);
    Some((
        Huffman::from_lengths(&lit_lengths, 288)?,
        Huffman::from_lengths(&[5; 32], 32)?,
    ))
}

fn dynamic_trees(bits: &mut Bits<'_>) -> Option<(Huffman, Huffman)> {
    let lit_count = bits.read(5)? as usize + 257;
    let dist_count = bits.read(5)? as usize + 1;
    let code_count = bits.read(4)? as usize + 4;
    if lit_count > 286 || dist_count > 32 {
        return None;
    }
    let mut code_lengths = [0u8; 19];
    for &slot in &CODE_ORDER[..code_count] {
        code_lengths[slot] = bits.read(3)? as u8;
    }
    let code_tree = Huffman::from_lengths(&code_lengths, 19)?;
    let mut lengths = Vec::with_capacity(lit_count + dist_count);
    while lengths.len() < lit_count + dist_count {
        match code_tree.symbol(bits)? {
            0..=15 => lengths.push(0),
            16 => {
                if lengths.is_empty() {
                    return None;
                }
                let count = bits.read(2)? as usize + 3;
                let value = *lengths.last()?;
                if lengths.len() + count > lit_count + dist_count {
                    return None;
                }
                lengths.resize(lengths.len() + count, value);
            }
            17 => {
                let count = bits.read(3)? as usize + 3;
                if lengths.len() + count > lit_count + dist_count {
                    return None;
                }
                lengths.resize(lengths.len() + count, 0);
            }
            18 => {
                let count = bits.read(7)? as usize + 11;
                if lengths.len() + count > lit_count + dist_count {
                    return None;
                }
                lengths.resize(lengths.len() + count, 0);
            }
            _ => return None,
        }
    }
    if lengths[256] == 0 {
        return None;
    }
    Some((
        Huffman::from_lengths(&lengths[..lit_count], lit_count)?,
        Huffman::from_lengths(&lengths[lit_count..], dist_count)?,
    ))
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_huffman_zlib_vector() {
        // zlib.compress(b"hello", 6), generated independently of this reader.
        let stream = [
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0, 6, 0x2c, 2, 0x15,
        ];
        assert_eq!(zlib_exact(&stream, 5).as_deref(), Some(b"hello".as_slice()));
        assert!(zlib_exact(&stream, 4).is_none());
        let mut corrupt = stream;
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(zlib_exact(&corrupt, 5).is_none());
        assert!(zlib_exact(&stream[..stream.len() - 1], 5).is_none());
    }

    fn stored(input: &[u8]) -> Vec<u8> {
        assert!(input.len() <= u16::MAX as usize);
        let mut out = vec![0x78, 0x01];
        out.push(1); // final stored block
        let len = input.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(input);
        out.extend_from_slice(&adler32(input).to_be_bytes());
        out
    }

    #[test]
    fn stored_blocks_and_bounds() {
        let input = b"synthetic XBCH payload".repeat(100);
        let stream = stored(&input);
        assert_eq!(zlib_exact(&stream, input.len()).unwrap(), input);
        assert!(zlib_exact(&stream, input.len() - 1).is_none());
        assert!(zlib_exact(&stream, input.len() + 1).is_none());
        let mut trailing = stream.clone();
        trailing.push(0);
        assert!(zlib_exact(&trailing, input.len()).is_none());
        let mut dictionary = stream;
        dictionary[1] |= 0x20;
        dictionary[1] -= ((u16::from(dictionary[0]) << 8 | u16::from(dictionary[1])) % 31) as u8;
        assert!(zlib_exact(&dictionary, input.len()).is_none());
    }
}
