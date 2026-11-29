//! Read-only PE32+ analysis. This crate never maps or changes an image.

use object::LittleEndian as LE;
use object::read::pe::{ImageNtHeaders, ImageOptionalHeader, PeFile64};

/// `IMAGE_FILE_MACHINE_AMD64`.
pub const MACHINE_AMD64: u16 = 0x8664;
/// `IMAGE_FILE_DLL`.
pub const FILE_DLL: u16 = 0x2000;

#[derive(Debug, thiserror::Error)]
pub enum PeError {
    #[error("unsupported image: {0}")]
    Unsupported(String),
    #[error("malformed image: {0}")]
    Malformed(String),
}

impl From<object::read::Error> for PeError {
    fn from(error: object::read::Error) -> Self {
        Self::Malformed(error.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct SectionInfo {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
}

#[derive(Debug, Clone)]
pub struct ImportModule {
    pub dll: String,
}

#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub machine: u16,
    pub characteristics: u16,
    pub subsystem: u16,
    pub dll_characteristics: u16,
    pub image_base: u64,
    pub size_of_image: u32,
    pub entry_rva: u32,
    pub sections: Vec<SectionInfo>,
    pub imports: Vec<ImportModule>,
}

impl ImageInfo {
    /// Parse an AMD64 PE32+ file without mapping or executing it.
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        if object::FileKind::parse(data)? != object::FileKind::Pe64 {
            return Err(PeError::Unsupported("expected PE32+".into()));
        }
        let file = PeFile64::parse(data)?;
        let nt = file.nt_headers();
        let header = nt.file_header();
        let optional = nt.optional_header();
        let machine = header.machine.get(LE).0;
        if machine != MACHINE_AMD64 {
            return Err(PeError::Unsupported(format!(
                "machine 0x{machine:04x} is not AMD64"
            )));
        }
        let sections: Vec<_> = file
            .section_table()
            .iter()
            .map(|section| SectionInfo {
                name: String::from_utf8_lossy(section.raw_name()).into_owned(),
                rva: section.virtual_address.get(LE),
                virtual_size: section.virtual_size.get(LE),
                file_offset: section.pointer_to_raw_data.get(LE),
                file_size: section.size_of_raw_data.get(LE),
            })
            .collect();
        for section in &sections {
            if u64::from(section.file_offset) + u64::from(section.file_size) > data.len() as u64 {
                return Err(PeError::Malformed(format!(
                    "section '{}' exceeds file bounds",
                    section.name
                )));
            }
        }
        let mut imports = Vec::new();
        if let Some(table) = file.import_table()? {
            let mut descriptors = table.descriptors()?;
            while let Some(descriptor) = descriptors.next()? {
                imports.push(ImportModule {
                    dll: String::from_utf8_lossy(table.name(descriptor.name.get(LE))?).into_owned(),
                });
            }
        }
        Ok(Self {
            machine,
            characteristics: header.characteristics.get(LE).0,
            subsystem: optional.subsystem().0,
            dll_characteristics: optional.dll_characteristics().0,
            image_base: optional.image_base(),
            size_of_image: optional.size_of_image(),
            entry_rva: optional.address_of_entry_point(),
            sections,
            imports,
        })
    }
    pub fn is_dll(&self) -> bool {
        self.characteristics & FILE_DLL != 0
    }
    pub fn rva_to_file_offset(&self, rva: u32) -> Option<u32> {
        self.sections.iter().find_map(|section| {
            let delta = rva.checked_sub(section.rva)?;
            let backed = if section.virtual_size == 0 {
                section.file_size
            } else {
                section.virtual_size.min(section.file_size)
            };
            (delta < backed).then(|| section.file_offset.checked_add(delta))?
        })
    }
}

pub mod layout {
    pub const DOS_E_LFANEW: usize = 0x3c;
    pub const NT_SIGNATURE_SIZE: usize = 4;
    pub const FILE_HEADER_SIZE: usize = 20;
    pub const FILE_HEADER_CHARACTERISTICS: usize = 18;
    pub const OPT_ADDRESS_OF_ENTRY_POINT: usize = 16;
    pub const OPT_CHECKSUM: usize = 64;
    pub const OPT_DLL_CHARACTERISTICS: usize = 70;
    pub const OPT_NUMBER_OF_RVA_AND_SIZES: usize = 108;
    pub const OPT_DATA_DIRECTORY: usize = 112;
    pub const DATA_DIRECTORY_SIZE: usize = 8;
    pub const IMPORT_DIRECTORY: usize = 1;
    pub const BOUND_IMPORT_DIRECTORY: usize = 11;
    pub const FORCE_INTEGRITY: u16 = 0x0080;
    pub fn read_u32(data: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            data.get(at..at.checked_add(4)?)?.try_into().ok()?,
        ))
    }
    pub fn file_header_offset(data: &[u8]) -> Option<usize> {
        usize::try_from(read_u32(data, DOS_E_LFANEW)?)
            .ok()?
            .checked_add(NT_SIGNATURE_SIZE)
    }
    pub fn optional_header_offset(data: &[u8]) -> Option<usize> {
        file_header_offset(data)?.checked_add(FILE_HEADER_SIZE)
    }
    pub fn data_directory_offset(data: &[u8], index: usize) -> Option<usize> {
        let optional = optional_header_offset(data)?;
        if index >= read_u32(data, optional.checked_add(OPT_NUMBER_OF_RVA_AND_SIZES)?)? as usize {
            return None;
        }
        optional
            .checked_add(OPT_DATA_DIRECTORY)?
            .checked_add(index.checked_mul(DATA_DIRECTORY_SIZE)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_the_test_executable_without_running_it() {
        let bytes = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let info = ImageInfo::parse(&bytes).unwrap();
        assert_eq!(info.machine, MACHINE_AMD64);
        assert!(!info.sections.is_empty());
        assert_ne!(info.entry_rva, 0);
    }
    #[test]
    fn rejects_non_pe_input() {
        assert!(ImageInfo::parse(b"not an image").is_err());
    }
}
