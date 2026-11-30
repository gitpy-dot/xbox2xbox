//! PC DXBC parts around emitted SM 6.6 DXIL.
//!
//! The D3D12 container hash and PSV/signature layouts are ported from
//! VIctory-7900XTX's `victory-shader::emit::container` under GPL-3.0-or-later.
//! This bounded emitter declares only the pixel output signature it produces.

use crate::dxbc::FourCC;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SigElement {
    pub name: String,
    pub index: u32,
    pub kind: u8,
    pub comp: u8,
    pub interp: u8,
    pub row: Option<u32>,
    pub col: u8,
    pub cols: u8,
    pub usage: u8,
}

impl SigElement {
    fn system_value(&self) -> u32 {
        match self.kind {
            1 => 6,
            2 => 8,
            3 => 1,
            4 => 4,
            5 => 5,
            6 => 2,
            7 => 3,
            10 => 7,
            12 => 10,
            13 => 9,
            14 => 66,
            15 => 70,
            16 => 64,
            17 => 65,
            18 => 68,
            19 => 67,
            20 => 69,
            28 => 23,
            30 => 25,
            _ => 0,
        }
    }

    fn sig_comp(&self) -> u32 {
        match self.comp {
            1 | 5 => 1,
            4 => 2,
            9 => 3,
            _ => 0,
        }
    }

    fn mask(&self) -> u8 {
        ((1 << self.cols) - 1) << self.col
    }
}

/// `ISG1`/`OSG1`: 32-byte rows followed by semantic names.
pub(crate) fn signature(elements: &[SigElement], input: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend((elements.len() as u32).to_le_bytes());
    out.extend(8u32.to_le_bytes());
    let mut offsets = Vec::with_capacity(elements.len());
    let mut next = 8 + 32 * elements.len() as u32;
    let mut names = Vec::new();
    for (i, element) in elements.iter().enumerate() {
        let shared = (element.kind != 0)
            .then(|| (0..i).find(|&j| elements[j].kind == element.kind))
            .flatten();
        match shared {
            Some(j) => offsets.push(offsets[j]),
            None => {
                offsets.push(next);
                next += element.name.len() as u32 + 1;
                names.push(&element.name);
            }
        }
    }
    let mut order: Vec<usize> = (0..elements.len()).collect();
    order.sort_by_key(|&i| (elements[i].row.unwrap_or(u32::MAX), offsets[i]));
    for i in order {
        let element = &elements[i];
        let offset = offsets[i];
        let used = element.usage << element.col;
        let rw = if input { used } else { !used & 0xf };
        for value in [
            0,
            offset,
            element.index,
            element.system_value(),
            element.sig_comp(),
            element.row.unwrap_or(u32::MAX),
        ] {
            out.extend(value.to_le_bytes());
        }
        out.extend([element.mask(), rw, 0, 0]);
        out.extend(0u32.to_le_bytes());
    }
    for name in names {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
    }
    out
}

pub(crate) struct Psv<'a> {
    pub stage: u8,
    pub inputs: &'a [SigElement],
    pub outputs: &'a [SigElement],
    pub threads: [u32; 3],
}

/// `PSV0` with runtime-info version 2 (validator 1.6).
pub(crate) fn psv(program: &Psv<'_>) -> Vec<u8> {
    let vectors = |elements: &[SigElement]| {
        elements
            .iter()
            .filter_map(|element| element.row)
            .map(|row| row + 1)
            .max()
            .unwrap_or(0)
    };
    let in_vectors = vectors(program.inputs);
    let out_vectors = vectors(program.outputs);
    let mut out = Vec::new();
    out.extend(48u32.to_le_bytes());
    let mut info = [0u8; 48];
    info[16..20].copy_from_slice(&0u32.to_le_bytes());
    info[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
    info[24] = program.stage;
    for (component, threads) in program.threads.into_iter().enumerate() {
        info[36 + 4 * component..40 + 4 * component].copy_from_slice(&threads.to_le_bytes());
    }
    info[28] = program.inputs.len() as u8;
    info[29] = program.outputs.len() as u8;
    info[31] = in_vectors as u8;
    info[32] = out_vectors as u8;
    out.extend(info);
    out.extend(0u32.to_le_bytes()); // resource count

    let mut strings = vec![0u8];
    let mut indices: Vec<u32> = Vec::new();
    let mut elements = Vec::new();
    for element in program.inputs.iter().chain(program.outputs) {
        let name = if element.kind == 0 {
            let needle: Vec<u8> = element.name.bytes().chain([0]).collect();
            match find(&strings, &needle) {
                Some(at) => at,
                None => {
                    strings.extend(&needle);
                    strings.len() - needle.len()
                }
            }
        } else {
            0
        };
        let index = match indices.iter().position(|&i| i == element.index) {
            Some(at) => at,
            None => {
                indices.push(element.index);
                indices.len() - 1
            }
        };
        let (start, alloc) = match element.row {
            Some(row) => (row as u8, 0x40 | (element.col << 4)),
            None => (0, 0),
        };
        elements.push((
            name as u32,
            index as u32,
            start,
            element.cols | alloc,
            element,
        ));
    }
    strings.resize(strings.len().next_multiple_of(4), 0);
    out.extend((strings.len() as u32).to_le_bytes());
    out.extend(&strings);
    out.extend((indices.len() as u32).to_le_bytes());
    for index in indices {
        out.extend(index.to_le_bytes());
    }
    if !elements.is_empty() {
        out.extend(16u32.to_le_bytes());
        for (name, index, start, cols, element) in elements {
            out.extend(name.to_le_bytes());
            out.extend(index.to_le_bytes());
            out.extend([
                1,
                start,
                cols,
                element.kind,
                element.sig_comp() as u8,
                element.interp,
                0,
                0,
            ]);
        }
    }
    if in_vectors > 0 && out_vectors > 0 {
        let scalars = |elements: &[SigElement]| {
            elements
                .iter()
                .filter_map(|element| {
                    element
                        .row
                        .map(|row| row * 4 + u32::from(element.col + element.cols))
                })
                .max()
                .unwrap_or(0)
        };
        let (ni, no) = (scalars(program.inputs), scalars(program.outputs));
        let per = (out_vectors * 4).div_ceil(32);
        for i in 0..in_vectors * 4 {
            for k in 0..per {
                let bits = if i < ni {
                    no.saturating_sub(32 * k).min(32)
                } else {
                    0
                };
                let mask = if bits == 32 {
                    u32::MAX
                } else {
                    (1 << bits) - 1
                };
                out.extend(mask.to_le_bytes());
            }
        }
    }
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Builds a DXBC container, aligning every part header to four bytes.
pub(crate) fn build(parts: &[(FourCC, &[u8])]) -> Vec<u8> {
    let table = 32 + 4 * parts.len();
    let total = parts
        .iter()
        .fold(table.next_multiple_of(4), |offset, (_, data)| {
            (offset + 8 + data.len()).next_multiple_of(4)
        });
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"DXBC");
    out.extend([0; 16]);
    out.extend(1u16.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out.extend((total as u32).to_le_bytes());
    out.extend((parts.len() as u32).to_le_bytes());
    let mut offset = table;
    for (_, data) in parts {
        out.extend((offset as u32).to_le_bytes());
        offset = (offset + 8 + data.len()).next_multiple_of(4);
    }
    for (fourcc, data) in parts {
        out.extend_from_slice(&fourcc.0);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    debug_assert_eq!(out.len(), total);
    let digest = hash(&out[20..]);
    out[4..20].copy_from_slice(&digest);
    out
}

/// The container hash D3D12 checks: MD5 with its nonstandard final padding.
pub(crate) fn hash(data: &[u8]) -> [u8; 16] {
    let len = data.len();
    let left = len % 64;
    let mut tail = Vec::with_capacity(128);
    if left < 56 {
        tail.extend(((len as u32) << 3).to_le_bytes());
        tail.extend(&data[len - left..]);
        tail.push(0x80);
        tail.resize(60, 0);
    } else {
        tail.extend(&data[len - left..]);
        tail.push(0x80);
        tail.resize(64, 0);
        tail.extend(((len as u32) << 3).to_le_bytes());
        tail.resize(124, 0);
    }
    tail.extend(((len as u32) << 1 | 1).to_le_bytes());
    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    for block in data[..len - left]
        .as_chunks::<64>()
        .0
        .iter()
        .chain(tail.as_chunks::<64>().0)
    {
        md5_block(&mut state, block);
    }
    let mut out = [0; 16];
    for (output, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        output.copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn md5_block(state: &mut [u32; 4], block: &[u8; 64]) {
    const S: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    const K: [u32; 64] = [
        0xd76a_a478,
        0xe8c7_b756,
        0x2420_70db,
        0xc1bd_ceee,
        0xf57c_0faf,
        0x4787_c62a,
        0xa830_4613,
        0xfd46_9501,
        0x6980_98d8,
        0x8b44_f7af,
        0xffff_5bb1,
        0x895c_d7be,
        0x6b90_1122,
        0xfd98_7193,
        0xa679_438e,
        0x49b4_0821,
        0xf61e_2562,
        0xc040_b340,
        0x265e_5a51,
        0xe9b6_c7aa,
        0xd62f_105d,
        0x0244_1453,
        0xd8a1_e681,
        0xe7d3_fbc8,
        0x21e1_cde6,
        0xc337_07d6,
        0xf4d5_0d87,
        0x455a_14ed,
        0xa9e3_e905,
        0xfcef_a3f8,
        0x676f_02d9,
        0x8d2a_4c8a,
        0xfffa_3942,
        0x8771_f681,
        0x6d9d_6122,
        0xfde5_380c,
        0xa4be_ea44,
        0x4bde_cfa9,
        0xf6bb_4b60,
        0xbebf_bc70,
        0x289b_7ec6,
        0xeaa1_27fa,
        0xd4ef_3085,
        0x0488_1d05,
        0xd9d4_d039,
        0xe6db_99e5,
        0x1fa2_7cf8,
        0xc4ac_5665,
        0xf429_2244,
        0x432a_ff97,
        0xab94_23a7,
        0xfc93_a039,
        0x655b_59c3,
        0x8f0c_cc92,
        0xffef_f47d,
        0x8584_5dd1,
        0x6fa8_7e4f,
        0xfe2c_e6e0,
        0xa301_4314,
        0x4e08_11a1,
        0xf753_7e82,
        0xbd3a_f235,
        0x2ad7_d2bb,
        0xeb86_d391,
    ];
    let x: [u32; 16] = std::array::from_fn(|i| {
        u32::from_le_bytes([
            block[4 * i],
            block[4 * i + 1],
            block[4 * i + 2],
            block[4 * i + 3],
        ])
    });
    let [mut a, mut b, mut c, mut d] = *state;
    for (i, &k) in K.iter().enumerate() {
        let (f, g) = match i / 16 {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let rotated = a
            .wrapping_add(f)
            .wrapping_add(k)
            .wrapping_add(x[g])
            .rotate_left(S[(i / 16) * 4 + i % 4]);
        (a, b, c, d) = (d, b.wrapping_add(rotated), b, c);
    }
    for (state, value) in state.iter_mut().zip([a, b, c, d]) {
        *state = state.wrapping_add(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_core_matches_standard() {
        let mut block = b"abc".to_vec();
        block.push(0x80);
        block.resize(56, 0);
        block.extend(24u64.to_le_bytes());
        let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
        md5_block(&mut state, block.as_slice().try_into().unwrap());
        let hex: String = state
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hex, "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn container_parts_are_aligned_and_round_trip() {
        let bytes = build(&[(FourCC::SFI0, &[0; 8]), (FourCC::HASH, &[0; 20])]);
        let parsed = crate::dxbc::Container::parse(&bytes).unwrap();
        assert_eq!(parsed.parts.len(), 2);
        assert!(parsed.parts.iter().all(|part| part.offset % 4 == 0));
        assert_eq!(parsed.digest, hash(&bytes[20..]));
    }
}
