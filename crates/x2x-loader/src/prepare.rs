//! Turns a title image into an inert copy for the Windows loader.
//!
//! Only headers, the import descriptor, the TLS callback pointer and one base
//! relocation are changed. Executable sections are never rewritten here.
//!
//! Ported from VIctory-7900XTX's `victory-loader/src/prepare.rs` under
//! GPL-3.0-or-later.

use x2x_pe::layout::{self, dir, dll_flags, file_flags};
use x2x_pe::{ImageInfo, PeError};

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Pe(#[from] PeError),
    #[error("cannot patch image: {0}")]
    Patch(&'static str),
}

/// An inert copy plus the metadata parsed from the original image.
#[derive(Debug, Clone)]
pub struct PreparedImage {
    /// Imports, TLS callbacks and the entry point as the title expects them.
    pub info: ImageInfo,
    /// Bytes to hand to the Windows loader.
    pub bytes: Vec<u8>,
    /// BLAKE3 of the original bytes, identifying the exact build.
    pub original_hash: blake3::Hash,
}

impl PreparedImage {
    /// Stable file name for the derived copy of one original build.
    pub fn file_name(&self) -> String {
        format!("x2x-image-{}.dll", &self.original_hash.to_hex()[..16])
    }
}

/// Produces an inert DLL copy without mapping or executing title code.
///
/// The DLL flag and cleared entry point stop Windows from calling the title.
/// The import directory points at its existing null descriptor, so Windows
/// allocates static TLS but resolves no imports. Bound imports are cleared.
/// TLS callbacks are disconnected and their DIR64 relocation is made a no-op,
/// so a rebase cannot turn the cleared pointer back into a callback address.
/// `FORCE_INTEGRITY` and the checksum are cleared because the copy is changed.
pub fn prepare(original: &[u8]) -> Result<PreparedImage, PrepareError> {
    let info = ImageInfo::parse(original)?;
    let mut bytes = original.to_vec();

    let file = layout::file_header_offset(&bytes).ok_or(PrepareError::Patch("no file header"))?;
    let optional =
        layout::optional_header_offset(&bytes).ok_or(PrepareError::Patch("no optional header"))?;

    write_u16(
        &mut bytes,
        file + layout::FILE_HEADER_CHARACTERISTICS,
        info.characteristics | file_flags::DLL,
    )?;
    write_u32(&mut bytes, optional + layout::OPT_ADDRESS_OF_ENTRY_POINT, 0)?;
    write_u32(&mut bytes, optional + layout::OPT_CHECKSUM, 0)?;
    write_u16(
        &mut bytes,
        optional + layout::OPT_DLL_CHARACTERISTICS,
        info.dll_characteristics & !dll_flags::FORCE_INTEGRITY,
    )?;

    // The parser walked one descriptor per real module up to the null
    // terminator, regardless of the recorded Size. Keep the IAT itself intact.
    if let Some(directory) = layout::data_directory_offset(&bytes, dir::IMPORT) {
        let rva = layout::read_u32(&bytes, directory)
            .ok_or(PrepareError::Patch("truncated import directory"))?;
        if rva != 0 {
            let terminator = u32::try_from(info.imports.len())
                .ok()
                .and_then(|count| count.checked_mul(IMPORT_DESCRIPTOR_SIZE))
                .and_then(|offset| rva.checked_add(offset))
                .ok_or(PrepareError::Patch("import terminator overflow"))?;
            file_range(&info, bytes.len(), terminator, IMPORT_DESCRIPTOR_SIZE)
                .ok_or(PrepareError::Patch("import terminator is not file-backed"))?;
            write_u32(&mut bytes, directory, terminator)?;
            write_u32(&mut bytes, directory + 4, IMPORT_DESCRIPTOR_SIZE)?;
        }
    }
    if let Some(directory) = layout::data_directory_offset(&bytes, dir::BOUND_IMPORT) {
        write(&mut bytes, directory, &[0; layout::DATA_DIRECTORY_SIZE])?;
    }

    if let Some(tls) = &info.tls {
        let field_rva = tls
            .directory_rva
            .checked_add(layout::TLS64_ADDRESS_OF_CALLBACKS as u32)
            .ok_or(PrepareError::Patch("TLS callback field overflow"))?;
        let field = file_range(&info, bytes.len(), tls.directory_rva, 32);
        if tls.callbacks_va != 0 || field.is_some() {
            let at = field
                .ok_or(PrepareError::Patch("TLS directory is not file-backed"))?
                .0
                + layout::TLS64_ADDRESS_OF_CALLBACKS;
            write_u64(&mut bytes, at, 0)?;
        }

        // A DIR64 relocation adds the rebase delta even to zero. Make every
        // relocation of this field absolute before clearing the pointer.
        for (entry, target) in dir64_relocations(&bytes, &info)? {
            if target == field_rva {
                write_u16(&mut bytes, entry, 0)?; // IMAGE_REL_BASED_ABSOLUTE
            }
        }
    }

    Ok(PreparedImage {
        info,
        bytes,
        original_hash: blake3::hash(original),
    })
}

const IMPORT_DESCRIPTOR_SIZE: u32 = 20;
const DIR64: u16 = 10;
#[cfg(test)]
const SCN_MEM_EXECUTE: u32 = 0x2000_0000;

/// A checked file range for an RVA and length.
fn file_range(info: &ImageInfo, file_len: usize, rva: u32, len: u32) -> Option<(usize, usize)> {
    let start = info.rva_to_file_offset(rva)? as usize;
    let end = start.checked_add(len as usize)?;
    (end <= file_len).then_some((start, len as usize))
}

/// Every DIR64 relocation as `(entry file offset, target RVA)`.
fn dir64_relocations(bytes: &[u8], info: &ImageInfo) -> Result<Vec<(usize, u32)>, PrepareError> {
    let mut out = Vec::new();
    let Some(directory) = layout::data_directory_offset(bytes, dir::BASERELOC) else {
        return Ok(out);
    };
    let (Some(rva), Some(size)) = (
        layout::read_u32(bytes, directory),
        layout::read_u32(bytes, directory + 4),
    ) else {
        return Err(PrepareError::Patch("truncated base relocation directory"));
    };
    if size == 0 {
        return Ok(out);
    }
    let Some(start) = info.rva_to_file_offset(rva) else {
        return Err(PrepareError::Patch(
            "base relocation table is not file-backed",
        ));
    };
    let start = start as usize;
    let end = start
        .checked_add(size as usize)
        .filter(|&end| end <= bytes.len())
        .ok_or(PrepareError::Patch("base relocation table outside file"))?;
    let mut at = start;
    while at < end {
        if at + 8 > end {
            return Err(PrepareError::Patch("truncated base relocation block"));
        }
        let page = layout::read_u32(bytes, at).ok_or(PrepareError::Patch("relocation page"))?;
        let block = layout::read_u32(bytes, at + 4)
            .ok_or(PrepareError::Patch("relocation block size"))? as usize;
        if block < 8 || !block.is_multiple_of(2) || at + block > end {
            return Err(PrepareError::Patch("invalid base relocation block size"));
        }
        for entry in (at + 8..at + block).step_by(2) {
            let value = u16::from_le_bytes(
                bytes
                    .get(entry..entry + 2)
                    .ok_or(PrepareError::Patch("truncated relocation entry"))?
                    .try_into()
                    .map_err(|_| PrepareError::Patch("relocation entry size"))?,
            );
            if value >> 12 == DIR64 {
                let target = page
                    .checked_add(u32::from(value & 0x0fff))
                    .ok_or(PrepareError::Patch("relocation target overflow"))?;
                out.push((entry, target));
            }
        }
        at += block;
    }
    Ok(out)
}

fn write_u16(bytes: &mut [u8], at: usize, value: u16) -> Result<(), PrepareError> {
    write(bytes, at, &value.to_le_bytes())
}

fn write_u32(bytes: &mut [u8], at: usize, value: u32) -> Result<(), PrepareError> {
    write(bytes, at, &value.to_le_bytes())
}

fn write_u64(bytes: &mut [u8], at: usize, value: u64) -> Result<(), PrepareError> {
    write(bytes, at, &value.to_le_bytes())
}

fn write(bytes: &mut [u8], at: usize, value: &[u8]) -> Result<(), PrepareError> {
    let end = at
        .checked_add(value.len())
        .ok_or(PrepareError::Patch("field overflow"))?;
    bytes
        .get_mut(at..end)
        .ok_or(PrepareError::Patch("header field outside file"))?
        .copy_from_slice(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_non_pe_portably() {
        assert!(matches!(prepare(b"MZ not a PE"), Err(PrepareError::Pe(_))));
    }

    #[cfg(windows)]
    fn own_image() -> Vec<u8> {
        std::fs::read(std::env::current_exe().expect("test executable path"))
            .expect("read test executable")
    }

    #[cfg(windows)]
    #[test]
    fn patches_headers_and_tls_but_not_executable_sections() {
        let original = own_image();
        let prepared = prepare(&original).unwrap();
        assert!(!prepared.info.is_dll(), "metadata describes the original");
        assert!(prepared.info.import_count() > 0);

        let patched = ImageInfo::parse(&prepared.bytes).unwrap();
        assert!(patched.is_dll());
        assert_eq!(patched.entry_rva, 0);
        assert!(patched.imports.is_empty());
        assert_eq!(patched.dll_characteristics & dll_flags::FORCE_INTEGRITY, 0);
        assert_eq!(prepared.bytes.len(), original.len());
        assert_eq!(patched.sections.len(), prepared.info.sections.len());

        if let Some(tls) = &patched.tls {
            assert_eq!(tls.callbacks_va, 0);
            let field = tls.directory_rva + layout::TLS64_ADDRESS_OF_CALLBACKS as u32;
            assert!(
                dir64_relocations(&prepared.bytes, &patched)
                    .unwrap()
                    .iter()
                    .all(|&(_, target)| target != field)
            );
        }

        for section in &prepared.info.sections {
            if section.characteristics & SCN_MEM_EXECUTE == 0 {
                continue;
            }
            let start = section.file_offset as usize;
            let end = start + section.file_size as usize;
            assert_eq!(
                &prepared.bytes[start..end],
                &original[start..end],
                "executable section {} changed during prepare",
                section.name
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn keeps_iat_slots_when_import_size_excludes_the_terminator() {
        let mut original = own_image();
        let info = ImageInfo::parse(&original).unwrap();
        let directory = layout::data_directory_offset(&original, dir::IMPORT).unwrap();
        let descriptor_bytes = u32::try_from(info.imports.len()).unwrap() * IMPORT_DESCRIPTOR_SIZE;
        write_u32(&mut original, directory + 4, descriptor_bytes).unwrap();

        let prepared = prepare(&original).unwrap();
        let empty = layout::read_u32(&prepared.bytes, directory).unwrap();
        assert_eq!(
            empty,
            layout::read_u32(&original, directory).unwrap() + descriptor_bytes
        );
        assert_eq!(
            layout::read_u32(&prepared.bytes, directory + 4),
            Some(IMPORT_DESCRIPTOR_SIZE)
        );
        let at = info.rva_to_file_offset(empty).unwrap() as usize;
        assert_eq!(
            &prepared.bytes[at..at + IMPORT_DESCRIPTOR_SIZE as usize],
            &[0; IMPORT_DESCRIPTOR_SIZE as usize]
        );
        for module in &prepared.info.imports {
            for entry in &module.entries {
                let at = info.rva_to_file_offset(entry.iat_slot_rva).unwrap() as usize;
                assert_eq!(
                    &prepared.bytes[at..at + 8],
                    &original[at..at + 8],
                    "an IAT slot changed during prepare"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn file_name_is_stable_per_build() {
        let original = own_image();
        assert_eq!(
            prepare(&original).unwrap().file_name(),
            prepare(&original).unwrap().file_name()
        );
    }
}
