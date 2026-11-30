//! Structured Xbox additions around a DXIL program.
//!
//! XDAT is an index at part offset `0x18`. Each twelve-byte record names a
//! blob by kind, offset and size. Kind `0x0a` is the compiler-options blob
//! `xbop`; its option payload is deliberately opaque here. This module checks
//! the index and every blob range rather than searching arbitrary bytes for a
//! magic string, which could mistake bitcode or trailer data for metadata.
//!
//! Layout observed in VIctory-7900XTX's `victory-shader::native`, ported under
//! GPL-3.0-or-later.

use crate::ShaderError;
use crate::dxbc::u32_at;

pub const XDAT_OFFSET: usize = 0x18;
pub const MAX_ENTRIES: usize = 64;
pub const KIND_XBOP: u32 = 0x0a;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XdatEntry {
    pub kind: u32,
    pub offset: u32,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xdat {
    /// The second header word (`0x24` in observed containers).
    pub header: u32,
    pub entries: Vec<XdatEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Xbop<'a> {
    /// Bytes after the four-byte `xbop` signature. Their option encoding is
    /// not interpreted by this front end.
    pub payload: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XboxMetadata<'a> {
    pub xdat: Option<Xdat>,
    pub xbop: Option<Xbop<'a>>,
}

/// Parses the XDAT index and all indexed blob bounds. A standard PC DXIL part
/// has no XDAT and therefore returns `Ok(None)`.
pub fn xdat(part: &[u8]) -> Result<Option<Xdat>, ShaderError> {
    if part.get(XDAT_OFFSET..XDAT_OFFSET + 4) != Some(b"XDAT") {
        return Ok(None);
    }
    let count = u32_at(part, XDAT_OFFSET + 4)? as usize;
    if count > MAX_ENTRIES {
        return Err(ShaderError::Malformed("implausible XDAT entry count"));
    }
    let table = XDAT_OFFSET
        .checked_add(12)
        .and_then(|start| start.checked_add(12 * count))
        .ok_or(ShaderError::Malformed("XDAT table size overflow"))?;
    if table > part.len() {
        return Err(ShaderError::Malformed("XDAT table out of bounds"));
    }
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let at = XDAT_OFFSET + 12 + 12 * index;
        let entry = XdatEntry {
            kind: u32_at(part, at)?,
            offset: u32_at(part, at + 4)?,
            size: u32_at(part, at + 8)?,
        };
        let start = entry.offset as usize;
        let end = start
            .checked_add(entry.size as usize)
            .ok_or(ShaderError::Malformed("XDAT blob range overflow"))?;
        if start < table || end > part.len() {
            return Err(ShaderError::Malformed("XDAT blob out of bounds"));
        }
        if entries.iter().any(|other: &XdatEntry| {
            let other_start = other.offset as usize;
            let other_end = other_start + other.size as usize;
            start < other_end && other_start < end
        }) {
            return Err(ShaderError::Malformed("overlapping XDAT blobs"));
        }
        entries.push(entry);
    }
    Ok(Some(Xdat {
        header: u32_at(part, XDAT_OFFSET + 8)?,
        entries,
    }))
}

pub fn metadata(part: &[u8]) -> Result<XboxMetadata<'_>, ShaderError> {
    let xdat = xdat(part)?;
    let xbop = match &xdat {
        Some(index) => index
            .entries
            .iter()
            .find(|entry| entry.kind == KIND_XBOP)
            .map(|entry| {
                let start = entry.offset as usize;
                let end = start + entry.size as usize;
                let blob = part
                    .get(start..end)
                    .ok_or(ShaderError::Malformed("XDAT xbop out of bounds"))?;
                if blob.get(..4) != Some(b"xbop") {
                    return Err(ShaderError::Malformed("XDAT xbop lacks its magic"));
                }
                Ok(Xbop {
                    payload: &blob[4..],
                })
            })
            .transpose()?,
        None => None,
    };
    Ok(XboxMetadata { xdat, xbop })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(entries: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = vec![0; XDAT_OFFSET];
        out.extend_from_slice(b"XDAT");
        out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x24u32.to_le_bytes());
        let mut offset = out.len() + 12 * entries.len();
        for &(kind, data) in entries {
            for value in [kind, offset as u32, data.len() as u32] {
                out.extend_from_slice(&value.to_le_bytes());
            }
            offset += data.len();
        }
        for &(_, data) in entries {
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn indexes_blobs_and_xbop_without_scanning_payloads() {
        let bytes = part(&[
            (KIND_XBOP, b"xbop\x01\0\0\0options"),
            (0x12, b"not metadata xbop"),
        ]);
        let meta = metadata(&bytes).unwrap();
        assert_eq!(meta.xdat.as_ref().unwrap().entries.len(), 2);
        assert_eq!(meta.xbop.unwrap().payload, b"\x01\0\0\0options");
        let standard = part(&[(0x12, b"xbop")]);
        assert_eq!(metadata(&standard).unwrap().xbop, None);
    }

    #[test]
    fn rejects_bad_tables_and_ranges() {
        let mut too_many = part(&[]);
        too_many[XDAT_OFFSET + 4..][..4].copy_from_slice(&65u32.to_le_bytes());
        assert!(xdat(&too_many).is_err());

        let mut truncated = part(&[(KIND_XBOP, b"xbop")]);
        truncated.pop();
        assert!(xdat(&truncated).is_err());

        let mut header = part(&[(KIND_XBOP, b"xbop")]);
        let entry = XDAT_OFFSET + 12;
        header[entry + 4..][..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(xdat(&header).is_err());

        let mut overlap = part(&[(KIND_XBOP, b"xbopAAAA"), (0x12, b"BBBB")]);
        let second = XDAT_OFFSET + 12 + 12;
        let first_offset = u32::from_le_bytes(overlap[XDAT_OFFSET + 16..][..4].try_into().unwrap());
        overlap[second + 4..][..4].copy_from_slice(&(first_offset + 1).to_le_bytes());
        overlap[second + 8..][..4].copy_from_slice(&1u32.to_le_bytes());
        assert!(xdat(&overlap).is_err());

        let bad_magic = part(&[(KIND_XBOP, b"nope")]);
        assert!(metadata(&bad_magic).is_err());
    }
}
