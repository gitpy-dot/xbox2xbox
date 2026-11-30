//! The DXBC container: a header, then a table of FourCC-tagged parts.
//!
//! Ported from VIctory-7900XTX's `victory-shader` under GPL-3.0-or-later.

use crate::ShaderError;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FourCC(pub [u8; 4]);

impl FourCC {
    pub const DXIL: Self = Self(*b"DXIL");
    pub const ACCC: Self = Self(*b"ACCC");
    pub const STAT: Self = Self(*b"STAT");
    pub const RTS0: Self = Self(*b"RTS0");
    pub const PSV0: Self = Self(*b"PSV0");
    pub const ISG1: Self = Self(*b"ISG1");
    pub const OSG1: Self = Self(*b"OSG1");
    pub const PSG1: Self = Self(*b"PSG1");
    pub const SFI0: Self = Self(*b"SFI0");
    pub const HASH: Self = Self(*b"HASH");
    pub const ILDB: Self = Self(*b"ILDB");
    pub const ILDN: Self = Self(*b"ILDN");
}

impl std::fmt::Debug for FourCC {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

impl std::fmt::Display for FourCC {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for &byte in &self.0 {
            let character = if byte.is_ascii_graphic() {
                byte as char
            } else {
                '.'
            };
            write!(f, "{character}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Part<'a> {
    pub fourcc: FourCC,
    pub offset: usize,
    pub data: &'a [u8],
}

#[derive(Debug, Clone)]
pub struct Container<'a> {
    pub digest: [u8; 16],
    pub version: (u16, u16),
    pub parts: Vec<Part<'a>>,
}

const HEADER_SIZE: usize = 0x20;
const MAX_PARTS: usize = 256;

impl<'a> Container<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self, ShaderError> {
        if data.len() < HEADER_SIZE || data.get(..4) != Some(b"DXBC") {
            return Err(ShaderError::NotDxbc);
        }
        let digest = data[4..20].try_into().expect("slice length is checked");
        let version = (u16_at(data, 0x14)?, u16_at(data, 0x16)?);
        let total = u32_at(data, 0x18)? as usize;
        if total > data.len() || total < HEADER_SIZE {
            return Err(ShaderError::Malformed("container size disagrees with data"));
        }
        let data = &data[..total];
        let count = u32_at(data, 0x1c)? as usize;
        if count > MAX_PARTS {
            return Err(ShaderError::Malformed("implausible part count"));
        }
        let table_end = HEADER_SIZE
            .checked_add(4 * count)
            .filter(|&end| end <= total)
            .ok_or(ShaderError::Malformed("part table out of bounds"))?;
        let mut parts = Vec::with_capacity(count);
        let mut ranges = Vec::with_capacity(count);
        for index in 0..count {
            let table_offset = HEADER_SIZE + 4 * index;
            let offset = u32_at(data, table_offset)? as usize;
            if offset < table_end || !offset.is_multiple_of(4) {
                return Err(ShaderError::Malformed(
                    "part offset is not aligned past the table",
                ));
            }
            let fourcc = FourCC(
                data.get(offset..offset + 4)
                    .ok_or(ShaderError::Malformed("part header out of bounds"))?
                    .try_into()
                    .expect("slice length is checked"),
            );
            if parts.iter().any(|part: &Part<'_>| part.fourcc == fourcc) {
                return Err(ShaderError::Malformed("duplicate part FourCC"));
            }
            let size = u32_at(data, offset + 4)? as usize;
            let body_end = (offset + 8)
                .checked_add(size)
                .ok_or(ShaderError::Malformed("part data out of bounds"))?;
            let body = data
                .get(offset + 8..body_end)
                .ok_or(ShaderError::Malformed("part data out of bounds"))?;
            ranges.push((offset, body_end));
            parts.push(Part {
                fourcc,
                offset,
                data: body,
            });
        }
        ranges.sort_unstable();
        if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) {
            return Err(ShaderError::Malformed("overlapping parts"));
        }
        Ok(Self {
            digest,
            version,
            parts,
        })
    }

    pub fn part(&self, fourcc: FourCC) -> Option<&Part<'a>> {
        self.parts.iter().find(|part| part.fourcc == fourcc)
    }
}

pub(crate) fn u16_at(data: &[u8], at: usize) -> Result<u16, ShaderError> {
    data.get(at..at + 2)
        .map(|bytes| u16::from_le_bytes(bytes.try_into().expect("slice length is checked")))
        .ok_or(ShaderError::Malformed("truncated"))
}

pub(crate) fn u32_at(data: &[u8], at: usize) -> Result<u32, ShaderError> {
    data.get(at..at + 4)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().expect("slice length is checked")))
        .ok_or(ShaderError::Malformed("truncated"))
}

pub(crate) fn u64_at(data: &[u8], at: usize) -> Result<u64, ShaderError> {
    data.get(at..at + 8)
        .map(|bytes| u64::from_le_bytes(bytes.try_into().expect("slice length is checked")))
        .ok_or(ShaderError::Malformed("truncated"))
}

#[cfg(test)]
pub fn build(parts: &[(FourCC, &[u8])]) -> Vec<u8> {
    let table = HEADER_SIZE + 4 * parts.len();
    let total = table + parts.iter().map(|(_, data)| 8 + data.len()).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&[0; 16]);
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&0_u16.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
    let mut offset = table;
    for (_, data) in parts {
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += 8 + data.len();
    }
    for (fourcc, data) in parts {
        out.extend_from_slice(&fourcc.0);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_parts() {
        let bytes = build(&[(FourCC::SFI0, &[1, 2, 3, 4]), (FourCC::HASH, &[9; 20])]);
        let container = Container::parse(&bytes).unwrap();
        assert_eq!(container.parts.len(), 2);
        assert_eq!(container.part(FourCC::SFI0).unwrap().data, &[1, 2, 3, 4]);
        assert_eq!(container.part(FourCC::HASH).unwrap().data.len(), 20);
        assert!(container.part(FourCC::DXIL).is_none());
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(Container::parse(b"nope").unwrap_err(), ShaderError::NotDxbc);
        let mut bytes = build(&[(FourCC::SFI0, &[0; 8])]);
        let last = bytes.len() - 1;
        bytes[0x20] = 0xff;
        assert!(Container::parse(&bytes).is_err());
        bytes.truncate(last);
        assert!(Container::parse(&bytes).is_err());
    }

    #[test]
    fn rejects_table_overlap_duplicates_and_overlapping_parts() {
        let mut bytes = build(&[(FourCC::SFI0, &[0; 8])]);
        bytes[0x1c..0x20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(
            Container::parse(&bytes).is_err(),
            "table count overflow/range"
        );

        let mut duplicate = build(&[(FourCC::SFI0, &[0; 8]), (FourCC::SFI0, &[0; 8])]);
        let second = HEADER_SIZE + 4;
        let offset = u32::from_le_bytes(duplicate[second..second + 4].try_into().unwrap());
        let first_offset = u32::from_le_bytes(duplicate[HEADER_SIZE..][..4].try_into().unwrap());
        duplicate[second..second + 4].copy_from_slice(&first_offset.to_le_bytes());
        assert!(offset > 0);
        assert!(Container::parse(&duplicate).is_err(), "duplicate FourCC");

        let mut overlap = build(&[(FourCC::SFI0, &[0; 16]), (FourCC::HASH, &[0; 16])]);
        let second = HEADER_SIZE + 4;
        let first = u32::from_le_bytes(overlap[HEADER_SIZE..][..4].try_into().unwrap());
        overlap[second..second + 4].copy_from_slice(&(first + 1).to_le_bytes());
        assert!(
            Container::parse(&overlap).is_err(),
            "overlap and misalignment"
        );
    }

    #[test]
    fn rejects_parts_inside_the_offset_table() {
        let bytes = build(&[(FourCC::SFI0, &[0; 8])]);
        let mut header = bytes;
        header[HEADER_SIZE..HEADER_SIZE + 4].copy_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        assert!(Container::parse(&header).is_err());
    }
}
