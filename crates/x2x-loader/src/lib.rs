//! Pure, non-executing preparation of a title image.

use x2x_pe::{FILE_DLL, ImageInfo, PeError, layout};

#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Pe(#[from] PeError),
    #[error("cannot patch image: {0}")]
    Patch(&'static str),
}

#[derive(Debug, Clone)]
pub struct PreparedImage {
    pub info: ImageInfo,
    pub bytes: Vec<u8>,
    pub original_hash: blake3::Hash,
}
impl PreparedImage {
    pub fn file_name(&self) -> String {
        format!("x2x-image-{}.dll", &self.original_hash.to_hex()[..16])
    }
}

/// Make an inert copy only; never map, load, or execute title code.
pub fn prepare(original: &[u8]) -> Result<PreparedImage, PrepareError> {
    let info = ImageInfo::parse(original)?;
    let mut bytes = original.to_vec();
    let file = layout::file_header_offset(&bytes).ok_or(PrepareError::Patch("no file header"))?;
    let optional =
        layout::optional_header_offset(&bytes).ok_or(PrepareError::Patch("no optional header"))?;
    write_u16(
        &mut bytes,
        file + layout::FILE_HEADER_CHARACTERISTICS,
        info.characteristics | FILE_DLL,
    )?;
    write_u32(&mut bytes, optional + layout::OPT_ADDRESS_OF_ENTRY_POINT, 0)?;
    write_u32(&mut bytes, optional + layout::OPT_CHECKSUM, 0)?;
    write_u16(
        &mut bytes,
        optional + layout::OPT_DLL_CHARACTERISTICS,
        info.dll_characteristics & !layout::FORCE_INTEGRITY,
    )?;
    if let Some(directory) = layout::data_directory_offset(&bytes, layout::IMPORT_DIRECTORY) {
        let rva = layout::read_u32(&bytes, directory)
            .ok_or(PrepareError::Patch("truncated import directory"))?;
        if rva != 0 {
            let terminator = u32::try_from(info.imports.len())
                .ok()
                .and_then(|n| n.checked_mul(20))
                .and_then(|n| rva.checked_add(n))
                .ok_or(PrepareError::Patch("import terminator overflow"))?;
            write_u32(&mut bytes, directory, terminator)?;
            write_u32(&mut bytes, directory + 4, 20)?;
        }
    }
    if let Some(directory) = layout::data_directory_offset(&bytes, layout::BOUND_IMPORT_DIRECTORY) {
        write(&mut bytes, directory, &[0; 8])?;
    }
    Ok(PreparedImage {
        info,
        bytes,
        original_hash: blake3::hash(original),
    })
}
fn write_u16(bytes: &mut [u8], at: usize, value: u16) -> Result<(), PrepareError> {
    write(bytes, at, &value.to_le_bytes())
}
fn write_u32(bytes: &mut [u8], at: usize, value: u32) -> Result<(), PrepareError> {
    write(bytes, at, &value.to_le_bytes())
}
fn write(bytes: &mut [u8], at: usize, value: &[u8]) -> Result<(), PrepareError> {
    bytes
        .get_mut(
            at..at
                .checked_add(value.len())
                .ok_or(PrepareError::Patch("field overflow"))?,
        )
        .ok_or(PrepareError::Patch("header field outside file"))?
        .copy_from_slice(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preparation_makes_an_inert_dll_copy() {
        let original = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let prepared = prepare(&original).unwrap();
        assert_eq!(prepared.bytes.len(), original.len());
        let patched = ImageInfo::parse(&prepared.bytes).unwrap();
        assert!(patched.is_dll());
        assert_eq!(patched.entry_rva, 0);
    }
}
