//! The DXIL program inside a container's `DXIL` (or `STAT`) part.
//!
//! Ported from VIctory-7900XTX's `victory-shader` under GPL-3.0-or-later.

use crate::{ShaderError, dxbc::u32_at};

const LLVM_BITCODE_MAGIC: [u8; 4] = [0x42, 0x43, 0xc0, 0xde];
#[cfg(test)]
const STANDARD_BITCODE_OFFSET: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind {
    Pixel,
    Vertex,
    Geometry,
    Hull,
    Domain,
    Compute,
    Library,
    RayGeneration,
    Intersection,
    AnyHit,
    ClosestHit,
    Miss,
    Callable,
    Mesh,
    Amplification,
    Node,
    Unknown(u16),
}

impl ShaderKind {
    fn from_raw(value: u16) -> Self {
        match value {
            0 => Self::Pixel,
            1 => Self::Vertex,
            2 => Self::Geometry,
            3 => Self::Hull,
            4 => Self::Domain,
            5 => Self::Compute,
            6 => Self::Library,
            7 => Self::RayGeneration,
            8 => Self::Intersection,
            9 => Self::AnyHit,
            10 => Self::ClosestHit,
            11 => Self::Miss,
            12 => Self::Callable,
            13 => Self::Mesh,
            14 => Self::Amplification,
            15 => Self::Node,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DxilProgram<'a> {
    pub kind: ShaderKind,
    pub shader_model: (u8, u8),
    pub dxil_version: u32,
    pub bitcode: &'a [u8],
    pub prefix: &'a [u8],
    pub trailer: &'a [u8],
    /// Complete DXIL part data, retained for structured XDAT/xbop parsing.
    pub part: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct XboxExtras {
    pub xdat: bool,
    pub xbop: bool,
}

impl<'a> DxilProgram<'a> {
    pub fn parse(part: &'a [u8]) -> Result<Self, ShaderError> {
        let version = u32_at(part, 0)?;
        let size = (u32_at(part, 4)? as usize)
            .checked_mul(4)
            .filter(|&size| size <= part.len() && size >= 24)
            .ok_or(ShaderError::Malformed(
                "program size disagrees with part size",
            ))?;
        let part = &part[..size];
        if part.get(8..12) != Some(b"DXIL") {
            return Err(ShaderError::Malformed("missing DXIL magic"));
        }
        let dxil_version = u32_at(part, 12)?;
        let offset = u32_at(part, 16)? as usize;
        let len = u32_at(part, 20)? as usize;
        let start = 8usize
            .checked_add(offset)
            .ok_or(ShaderError::Malformed("bitcode out of bounds"))?;
        let end = start
            .checked_add(len)
            .ok_or(ShaderError::Malformed("bitcode out of bounds"))?;
        let bitcode = part
            .get(start..end)
            .ok_or(ShaderError::Malformed("bitcode out of bounds"))?;
        if bitcode.get(..4) != Some(&LLVM_BITCODE_MAGIC) {
            return Err(ShaderError::Malformed("bitcode lacks LLVM magic"));
        }
        let prefix = part
            .get(24..start)
            .ok_or(ShaderError::Malformed("bitcode offset too small"))?;
        Ok(Self {
            kind: ShaderKind::from_raw((version >> 16) as u16),
            shader_model: (((version >> 4) & 0xf) as u8, (version & 0xf) as u8),
            dxil_version,
            bitcode,
            prefix,
            trailer: &part[end..],
            part,
        })
    }

    pub fn is_standard_layout(&self) -> bool {
        self.prefix.is_empty() && self.trailer.is_empty()
    }

    /// Parses XDAT and its indexed `xbop` blob. Unlike a byte search, this
    /// rejects truncated tables, overlapping blobs and false `xbop` strings
    /// in arbitrary trailer data.
    pub fn xbox_metadata(&self) -> Result<crate::xbox::XboxMetadata<'a>, ShaderError> {
        crate::xbox::metadata(self.part)
    }

    pub fn xbox_extras(&self) -> XboxExtras {
        match self.xbox_metadata() {
            Ok(metadata) => XboxExtras {
                xdat: metadata.xdat.is_some(),
                xbop: metadata.xbop.is_some(),
            },
            Err(_) => XboxExtras {
                xdat: self.prefix.starts_with(b"XDAT"),
                xbop: false,
            },
        }
    }
}

#[cfg(test)]
pub fn build_standard(
    kind: u16,
    shader_model: (u8, u8),
    dxil_version: u32,
    bitcode: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    let version =
        (u32::from(kind) << 16) | (u32::from(shader_model.0) << 4) | u32::from(shader_model.1);
    let padded = bitcode.len().next_multiple_of(4);
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&(((24 + padded) / 4) as u32).to_le_bytes());
    out.extend_from_slice(b"DXIL");
    out.extend_from_slice(&dxil_version.to_le_bytes());
    out.extend_from_slice(&STANDARD_BITCODE_OFFSET.to_le_bytes());
    out.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
    out.extend_from_slice(bitcode);
    out.resize(24 + padded, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fake_bitcode() -> Vec<u8> {
        let mut bitcode = LLVM_BITCODE_MAGIC.to_vec();
        bitcode.extend_from_slice(&[0xaa; 12]);
        bitcode
    }
    #[test]
    fn parses_standard_layout() {
        let bytes = build_standard(0, (6, 0), 0x100, &fake_bitcode());
        let program = DxilProgram::parse(&bytes).unwrap();
        assert_eq!(program.kind, ShaderKind::Pixel);
        assert_eq!(program.shader_model, (6, 0));
        assert!(program.is_standard_layout());
        assert_eq!(program.xbox_extras(), XboxExtras::default());
    }
    #[test]
    fn detects_xbox_layout() {
        let bitcode = fake_bitcode();
        let trailer = b"xbop\x02\0\0\0";
        let blob_offset = 24 + 24 + bitcode.len();
        let mut xdat = Vec::new();
        xdat.extend_from_slice(b"XDAT");
        xdat.extend_from_slice(&1u32.to_le_bytes());
        xdat.extend_from_slice(&0x24u32.to_le_bytes());
        for value in [0x0au32, blob_offset as u32, trailer.len() as u32] {
            xdat.extend_from_slice(&value.to_le_bytes());
        }
        let size = 24 + xdat.len() + bitcode.len() + trailer.len();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&((5u32 << 16) | 0x65).to_le_bytes());
        bytes.extend_from_slice(&((size / 4) as u32).to_le_bytes());
        bytes.extend_from_slice(b"DXIL");
        bytes.extend_from_slice(&0x105u32.to_le_bytes());
        bytes.extend_from_slice(&(16 + xdat.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
        bytes.resize(24, 0);
        bytes.extend_from_slice(&xdat);
        bytes.extend_from_slice(&bitcode);
        bytes.extend_from_slice(trailer);
        let program = DxilProgram::parse(&bytes).unwrap();
        assert_eq!(program.kind, ShaderKind::Compute);
        assert!(!program.is_standard_layout());
        assert_eq!(
            program.xbox_extras(),
            XboxExtras {
                xdat: true,
                xbop: true
            }
        );
        assert_eq!(
            program.xbox_metadata().unwrap().xbop.unwrap().payload,
            &trailer[4..]
        );
        assert_eq!(program.bitcode, bitcode);
    }

    #[test]
    fn does_not_treat_an_unindexed_trailer_string_as_xbop() {
        let mut bytes = build_standard(5, (6, 5), 0x105, &fake_bitcode());
        bytes.extend_from_slice(b"padding xbop");
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        let size = (bytes.len() / 4) as u32;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        let program = DxilProgram::parse(&bytes).unwrap();
        assert!(!program.xbox_extras().xbop);
    }
    #[test]
    fn rejects_missing_bitcode_magic() {
        let bytes = build_standard(0, (6, 0), 0x100, &[0; 16]);
        assert!(DxilProgram::parse(&bytes).is_err());
    }
}
