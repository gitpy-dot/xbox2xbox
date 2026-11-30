//! Parsing of a complete PE32+ image: headers, sections, imports, exports,
//! TLS and the CodeView build record.
//!
//! Ported from VIctory-7900XTX's `victory-pe` under GPL-3.0-or-later.

use object::LittleEndian as LE;
use object::Object;
use object::pe::{self, ImageNtHeaders64};
use object::read::pe::{
    ImageNtHeaders, ImageOptionalHeader, ImageThunkData as _, Import, ImportTable, ImportThunkList,
    PeFile64,
};

use crate::layout::{self, dir};
use crate::{MACHINE_AMD64, PeError};

/// Everything we need to know about a PE32+ image, extracted in one pass.
#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub machine: u16,
    /// `IMAGE_FILE_HEADER::Characteristics`.
    pub characteristics: u16,
    pub timestamp: u32,
    pub subsystem: u16,
    /// `IMAGE_OPTIONAL_HEADER64::DllCharacteristics`.
    pub dll_characteristics: u16,
    pub image_base: u64,
    pub size_of_image: u32,
    pub entry_rva: u32,
    pub stack_reserve: u64,
    pub stack_commit: u64,
    pub sections: Vec<SectionInfo>,
    pub imports: Vec<ImportModule>,
    pub delay_imports: Vec<ImportModule>,
    pub exports: Vec<ExportInfo>,
    pub tls: Option<TlsInfo>,
    pub has_relocations: bool,
    pub has_exception_table: bool,
    pub has_load_config: bool,
    pub codeview: Option<CodeViewInfo>,
}

#[derive(Debug, Clone)]
pub struct SectionInfo {
    pub name: String,
    pub rva: u32,
    pub virtual_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub characteristics: u32,
}

/// One imported DLL and the functions taken from it.
#[derive(Debug, Clone)]
pub struct ImportModule {
    /// DLL name exactly as written in the image (case preserved).
    pub dll: String,
    pub entries: Vec<ImportEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEntry {
    pub symbol: ImportSymbol,
    /// RVA of the 8-byte IAT slot the loader must fill in.
    pub iat_slot_rva: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ImportSymbol {
    Name { hint: u16, name: String },
    Ordinal(u16),
}

impl std::fmt::Display for ImportSymbol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ImportSymbol::Name { name, .. } => f.write_str(name),
            ImportSymbol::Ordinal(o) => write!(f, "#{o}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportInfo {
    pub name: Option<String>,
    pub ordinal: u16,
    /// `None` for forwarded exports.
    pub rva: Option<u32>,
    /// `"dll.name"` or `"dll.#ordinal"` for forwarded exports.
    pub forward: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TlsInfo {
    /// RVA of `IMAGE_TLS_DIRECTORY64`.
    pub directory_rva: u32,
    /// VA (at the preferred base) of the callback array, 0 if none.
    pub callbacks_va: u64,
    /// Callback RVAs, in call order.
    pub callback_rvas: Vec<u32>,
}

/// CodeView (RSDS) record: identifies the exact build that produced an image.
#[derive(Debug, Clone)]
pub struct CodeViewInfo {
    pub pdb_path: String,
    pub guid: [u8; 16],
    pub age: u32,
}

impl CodeViewInfo {
    /// The key symbol servers use: GUID (Windows byte order) + age.
    pub fn symbol_key(&self) -> String {
        let g = &self.guid;
        let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
        let d2 = u16::from_le_bytes([g[4], g[5]]);
        let d3 = u16::from_le_bytes([g[6], g[7]]);
        let mut s = format!("{d1:08X}{d2:04X}{d3:04X}");
        for b in &g[8..] {
            s.push_str(&format!("{b:02X}"));
        }
        s.push_str(&format!("{:X}", self.age));
        s
    }
}

/// Upper bound on TLS callbacks we are willing to walk (defends against garbage).
const MAX_TLS_CALLBACKS: usize = 1024;

impl ImageInfo {
    /// Parses a complete PE32+ x86-64 image from its file bytes.
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        let kind = object::FileKind::parse(data)?;
        if kind != object::FileKind::Pe64 {
            return Err(PeError::Unsupported(format!(
                "expected PE32+, found {kind:?}"
            )));
        }
        let file = PeFile64::parse(data)?;
        let nt = file.nt_headers();
        let fh = nt.file_header();
        let opt = nt.optional_header();

        let machine = fh.machine.get(LE).0;
        if machine != MACHINE_AMD64 {
            return Err(PeError::Unsupported(format!(
                "machine 0x{machine:04x} is not AMD64"
            )));
        }

        let size_of_image = opt.size_of_image();
        let image_base = opt.image_base();
        if size_of_image == 0 {
            return Err(PeError::Malformed("SizeOfImage is zero".into()));
        }
        if image_base.checked_add(u64::from(size_of_image)).is_none() {
            return Err(PeError::Malformed("image address range overflows".into()));
        }

        let sections: Vec<SectionInfo> = file
            .section_table()
            .iter()
            .map(|s| SectionInfo {
                name: section_name(s.raw_name()),
                rva: s.virtual_address.get(LE),
                virtual_size: s.virtual_size.get(LE),
                file_offset: s.pointer_to_raw_data.get(LE),
                file_size: s.size_of_raw_data.get(LE),
                characteristics: s.characteristics.get(LE).0,
            })
            .collect();

        // Validate section raw-data boundaries before accepting
        // the PE image.
        for section in &sections {
            if section.file_size != 0 {
                let start = u64::from(section.file_offset);
                let size = u64::from(section.file_size);

                let Some(end) = start.checked_add(size) else {
                    return Err(PeError::Malformed(format!(
                        "section '{}' has invalid raw-data bounds",
                        section.name
                    )));
                };

                if end > data.len() as u64 {
                    return Err(PeError::Malformed(format!(
                        "section '{}' extends beyond file bounds",
                        section.name
                    )));
                }
            }

            // The loader maps the declared virtual bytes. Raw data may be
            // alignment-padded past VirtualSize; that padding is not part of
            // the section's loaded range.
            let loaded_size = if section.virtual_size == 0 {
                section.file_size
            } else {
                section.virtual_size
            };
            let loaded_end = u64::from(section.rva).checked_add(u64::from(loaded_size));
            if loaded_end.is_none_or(|end| end > u64::from(size_of_image)) {
                return Err(PeError::Malformed(format!(
                    "section '{}' extends beyond SizeOfImage",
                    section.name
                )));
            }
        }

        // Every RVA-based directory must describe a range inside the image.
        // The security directory is the exception: its RVA field is a file
        // offset, not an RVA.
        for (index, directory) in file.data_directories().iter().enumerate() {
            let rva = directory.virtual_address.get(LE);
            if rva == 0 || index == dir::SECURITY {
                continue;
            }
            let end = rva.checked_add(directory.size.get(LE));
            if end.is_none_or(|end| end > size_of_image) {
                return Err(PeError::Malformed(format!(
                    "data directory {index} extends beyond SizeOfImage"
                )));
            }
        }

        let dir_present = |index: usize| {
            file.data_directory(index)
                .is_some_and(|d| d.virtual_address.get(LE) != 0 && d.size.get(LE) != 0)
        };

        let imports = match file.import_table()? {
            Some(table) => parse_imports(&file, data, &table, size_of_image)?,
            None => Vec::new(),
        };
        let delay_imports = parse_delay_imports(&file, data, image_base, size_of_image)?;
        let exports = parse_exports(&file, image_base, size_of_image)?;
        let tls = parse_tls(&file, data, image_base, size_of_image)?;
        let codeview = file.pdb_info()?.map(|cv| CodeViewInfo {
            pdb_path: String::from_utf8_lossy(cv.path()).into_owned(),
            guid: cv.guid(),
            age: cv.age(),
        });

        Ok(ImageInfo {
            machine,
            characteristics: fh.characteristics.get(LE).0,
            timestamp: fh.time_date_stamp.get(LE),
            subsystem: opt.subsystem().0,
            dll_characteristics: opt.dll_characteristics().0,
            image_base,
            size_of_image,
            entry_rva: opt.address_of_entry_point(),
            stack_reserve: opt.size_of_stack_reserve(),
            stack_commit: opt.size_of_stack_commit(),
            sections,
            imports,
            delay_imports,
            exports,
            tls,
            has_relocations: dir_present(dir::BASERELOC)
                && !has_flag(
                    fh.characteristics.get(LE).0,
                    layout::file_flags::RELOCS_STRIPPED,
                ),
            has_exception_table: dir_present(dir::EXCEPTION),
            has_load_config: dir_present(dir::LOAD_CONFIG),
            codeview,
        })
    }

    pub fn is_dll(&self) -> bool {
        has_flag(self.characteristics, layout::file_flags::DLL)
    }

    /// Maps an RVA to an offset in the file, if it is backed by file data.
    pub fn rva_to_file_offset(&self, rva: u32) -> Option<u32> {
        self.sections.iter().find_map(|s| {
            let delta = rva.checked_sub(s.rva)?;
            // Raw data may be padded past the virtual size; that padding is
            // not part of the section in memory.
            let backed = match s.virtual_size {
                0 => s.file_size,
                vs => vs.min(s.file_size),
            };
            // Header values are untrusted: an offset near 4 GiB overflows.
            (delta < backed).then(|| s.file_offset.checked_add(delta))?
        })
    }

    pub fn import_count(&self) -> usize {
        self.imports.iter().map(|m| m.entries.len()).sum()
    }

    pub fn subsystem_name(&self) -> &'static str {
        use layout::subsystem::*;
        match self.subsystem {
            WINDOWS_GUI => "windows-gui",
            WINDOWS_CUI => "windows-cui",
            XBOX => "xbox",
            XBOX_CODE_CATALOG => "xbox-code-catalog",
            _ => "other",
        }
    }
}

fn has_flag(value: u16, flag: u16) -> bool {
    value & flag != 0
}

fn utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn section_name(raw: &[u8]) -> String {
    let len = raw.iter().position(|&byte| byte == 0).unwrap_or(raw.len());
    utf8(&raw[..len])
}

/// Locate file-backed bytes at an RVA. `object`'s convenience import parser
/// assumes that descriptors, thunks and names share one section; valid PE files
/// do not have to satisfy that assumption.
fn section_at_rva<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    rva: u32,
    what: &str,
) -> Result<(&'data [u8], u32), PeError> {
    file.section_table()
        .pe_data_containing(data, rva)
        .ok_or_else(|| {
            PeError::Malformed(format!(
                "{what} at {rva:#x} is outside file-backed sections"
            ))
        })
}

fn slice_at_rva<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    rva: u32,
    len: usize,
    what: &str,
) -> Result<&'data [u8], PeError> {
    let (section, section_rva) = section_at_rva(file, data, rva, what)?;
    let offset =
        usize::try_from(rva.checked_sub(section_rva).ok_or_else(|| {
            PeError::Malformed(format!("{what} at {rva:#x} is outside its section"))
        })?)
        .map_err(|_| PeError::Malformed(format!("{what} offset does not fit usize")))?;
    let end = offset
        .checked_add(len)
        .ok_or_else(|| PeError::Malformed(format!("{what} at {rva:#x} has overflowing bounds")))?;
    section
        .get(offset..end)
        .ok_or_else(|| PeError::Malformed(format!("{what} at {rva:#x} is truncated")))
}

fn cstring<'a>(bytes: &'a [u8], what: &str) -> Result<&'a [u8], PeError> {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .ok_or_else(|| PeError::Malformed(format!("unterminated {what}")))?;
    if end == 0 {
        return Err(PeError::Malformed(format!("empty {what}")));
    }
    Ok(&bytes[..end])
}

fn cstring_at_rva<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    rva: u32,
    what: &str,
) -> Result<&'data [u8], PeError> {
    let (section, section_rva) = section_at_rva(file, data, rva, what)?;
    let offset =
        usize::try_from(rva.checked_sub(section_rva).ok_or_else(|| {
            PeError::Malformed(format!("{what} at {rva:#x} is outside its section"))
        })?)
        .map_err(|_| PeError::Malformed(format!("{what} offset does not fit usize")))?;
    cstring(
        section
            .get(offset..)
            .ok_or_else(|| PeError::Malformed(format!("{what} at {rva:#x} is truncated")))?,
        what,
    )
}

fn thunks_at_rva<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    rva: u32,
) -> Result<ImportThunkList<'data>, PeError> {
    let (section, section_rva) = section_at_rva(file, data, rva, "import thunk table")?;
    Ok(ImportTable::new(section, section_rva, rva).thunks(rva)?)
}

fn import_from_thunk<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    thunk: pe::ImageThunkData64,
) -> Result<Import<'data>, PeError> {
    if thunk.is_ordinal() {
        return Ok(Import::Ordinal(thunk.ordinal()));
    }
    let name_rva = thunk.address();
    let (section, section_rva) = section_at_rva(file, data, name_rva, "import hint/name")?;
    let offset = usize::try_from(name_rva.checked_sub(section_rva).ok_or_else(|| {
        PeError::Malformed(format!(
            "import hint/name at {name_rva:#x} is outside its section"
        ))
    })?)
    .map_err(|_| PeError::Malformed("import hint/name offset does not fit usize".into()))?;
    let hint = layout::read_u16(section, offset)
        .ok_or_else(|| PeError::Malformed("truncated import hint".into()))?;
    let name_offset = offset
        .checked_add(2)
        .ok_or_else(|| PeError::Malformed("import name offset overflows".into()))?;
    let name = cstring(
        section
            .get(name_offset..)
            .ok_or_else(|| PeError::Malformed("truncated import name".into()))?,
        "import name",
    )?;
    Ok(Import::Name(hint, name))
}

fn convert_import(import: Import<'_>) -> ImportSymbol {
    match import {
        Import::Ordinal(o) => ImportSymbol::Ordinal(o),
        Import::Name(hint, name) => ImportSymbol::Name {
            hint,
            name: utf8(name),
        },
    }
}

fn parse_imports<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    table: &ImportTable<'data>,
    size_of_image: u32,
) -> Result<Vec<ImportModule>, PeError> {
    let mut modules = Vec::new();
    let mut descriptors = table.descriptors()?;
    while let Some(desc) = descriptors.next()? {
        let iat_rva = desc.first_thunk.get(LE);
        if iat_rva == 0 {
            return Err(PeError::Malformed(
                "import descriptor has a null IAT".into(),
            ));
        }
        // Prefer the unbound name table; fall back to the IAT for old linkers.
        let int_rva = match desc.original_first_thunk.get(LE) {
            0 => iat_rva,
            rva => rva,
        };
        if int_rva == 0 {
            return Err(PeError::Malformed(
                "import descriptor has a null name table".into(),
            ));
        }
        modules.push(ImportModule {
            dll: utf8(cstring_at_rva(
                file,
                data,
                desc.name.get(LE),
                "import DLL name",
            )?),
            entries: entries(
                file,
                data,
                thunks_at_rva(file, data, int_rva)?,
                iat_rva,
                size_of_image,
            )?,
        });
    }
    Ok(modules)
}

fn parse_delay_imports<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    image_base: u64,
    size_of_image: u32,
) -> Result<Vec<ImportModule>, PeError> {
    let Some(table) = file.delay_load_import_table()? else {
        return Ok(Vec::new());
    };
    let mut modules = Vec::new();
    let mut descriptors = table.descriptors()?;
    while let Some(desc) = descriptors.next()? {
        let rva_based = desc.attributes.get(LE) & pe::IMAGE_DELAYLOAD_RVA_BASED != 0;
        let to_rva = |address: u32| {
            if rva_based {
                Ok(address)
            } else {
                // Legacy delay descriptors store preferred-image VAs in their
                // DWORD address fields instead of RVAs.
                va_to_rva(u64::from(address), image_base, size_of_image)
            }
        };
        let dll_name_rva = to_rva(desc.dll_name_rva.get(LE))?;
        let int_rva = to_rva(desc.import_name_table_rva.get(LE))?;
        let iat_rva = to_rva(desc.import_address_table_rva.get(LE))?;
        if dll_name_rva == 0 || int_rva == 0 || iat_rva == 0 {
            return Err(PeError::Malformed(
                "delay-import descriptor has a null name or table address".into(),
            ));
        }
        modules.push(ImportModule {
            dll: utf8(cstring_at_rva(
                file,
                data,
                dll_name_rva,
                "delay-import DLL name",
            )?),
            entries: entries(
                file,
                data,
                thunks_at_rva(file, data, int_rva)?,
                iat_rva,
                size_of_image,
            )?,
        });
    }
    Ok(modules)
}

/// Pairs each name-table entry with its IAT slot. The IAT RVA is not checked
/// by `object`, so every slot is checked to lie inside the image here.
fn entries<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    mut thunks: ImportThunkList<'data>,
    iat_rva: u32,
    size_of_image: u32,
) -> Result<Vec<ImportEntry>, PeError> {
    let mut entries = Vec::new();
    while let Some(thunk) = thunks.next::<ImageNtHeaders64>()? {
        let offset = entries
            .len()
            .checked_mul(8)
            .and_then(|offset| u32::try_from(offset).ok())
            .ok_or_else(|| PeError::Malformed("import IAT offset overflows".into()))?;
        let iat_slot_rva = iat_rva
            .checked_add(offset)
            .filter(|&rva| rva != 0)
            .filter(|&rva| rva.checked_add(8).is_some_and(|end| end <= size_of_image))
            .ok_or_else(|| {
                PeError::Malformed(format!("IAT at {iat_rva:#x} runs outside the image"))
            })?;
        entries.push(ImportEntry {
            symbol: convert_import(import_from_thunk(file, data, thunk)?),
            iat_slot_rva,
        });
    }
    Ok(entries)
}

fn parse_exports(
    file: &PeFile64<'_>,
    image_base: u64,
    size_of_image: u32,
) -> Result<Vec<ExportInfo>, PeError> {
    use object::read::{ExportFlags, ExportTarget as ReadTarget, NameOrOrdinal};

    // The PE-specific table keeps one name per address-table slot, so two
    // names sharing an ordinal lose all but the last one. The generic
    // iterator yields every name, then the ordinal-only entries.
    let parsed = file
        .exports()
        .map_err(|e| PeError::Malformed(format!("export table: {e}")))?;
    let mut exports = Vec::new();
    for export in parsed {
        let e = export.map_err(|e| PeError::Malformed(format!("export: {e}")))?;
        let ExportFlags::Pe { ordinal } = e.flags() else {
            return Err(PeError::Malformed("non-PE export in a PE image".into()));
        };
        let name = match e.name() {
            NameOrOrdinal::Name(name) => Some(utf8(name)),
            NameOrOrdinal::Ordinal(_) => None,
        };
        let (rva, forward) = match e.target() {
            // The generic iterator adds the image base to an address.
            ReadTarget::Address { address } => {
                let rva = address.wrapping_sub(image_base) as u32;
                // A zero address-table entry is a hole, not an export.
                // The generic iterator skips holes only in its ordinal
                // pass, so filter named holes here too.
                if rva == 0 {
                    continue;
                }
                if rva >= size_of_image {
                    return Err(PeError::Malformed(format!(
                        "export RVA {rva:#x} is outside the image"
                    )));
                }
                (Some(rva), None)
            }
            ReadTarget::Reexport { library, name } => {
                if library.is_empty() {
                    return Err(PeError::Malformed("forwarded export has no DLL".into()));
                }
                let symbol = match name {
                    NameOrOrdinal::Name(name) => utf8(name),
                    NameOrOrdinal::Ordinal(ordinal) => format!("#{ordinal}"),
                };
                (None, Some(format!("{}.{}", utf8(library), symbol)))
            }
            _ => return Err(PeError::Malformed("unsupported export target".into())),
        };
        exports.push(ExportInfo {
            name,
            ordinal: ordinal.0,
            rva,
            forward,
        });
    }
    Ok(exports)
}

fn parse_tls<'data>(
    file: &PeFile64<'data>,
    data: &'data [u8],
    image_base: u64,
    size_of_image: u32,
) -> Result<Option<TlsInfo>, PeError> {
    let Some(dd) = file.data_directory(pe::IMAGE_DIRECTORY_ENTRY_TLS) else {
        return Ok(None);
    };
    let directory_rva = dd.virtual_address.get(LE);
    if directory_rva == 0 {
        return Ok(None);
    }
    if dd.size.get(LE) < layout::TLS64_SIZE as u32 {
        return Err(PeError::Malformed(
            "TLS directory is smaller than IMAGE_TLS_DIRECTORY64".into(),
        ));
    }
    let tls = slice_at_rva(
        file,
        data,
        directory_rva,
        layout::TLS64_SIZE,
        "TLS directory",
    )?;
    let callbacks_va = layout::read_u64(tls, layout::TLS64_ADDRESS_OF_CALLBACKS)
        .ok_or_else(|| PeError::Malformed("truncated TLS directory".into()))?;

    let mut callback_rvas = Vec::new();
    if callbacks_va != 0 {
        let array_rva = va_to_rva(callbacks_va, image_base, size_of_image)?;
        let mut terminated = false;
        for index in 0..MAX_TLS_CALLBACKS {
            let offset = u32::try_from(index)
                .ok()
                .and_then(|index| index.checked_mul(8))
                .ok_or_else(|| PeError::Malformed("TLS callback offset overflows".into()))?;
            let slot_rva = array_rva
                .checked_add(offset)
                .ok_or_else(|| PeError::Malformed("TLS callback address overflows".into()))?;
            let slot = slice_at_rva(file, data, slot_rva, 8, "TLS callback slot")?;
            let va = u64::from_le_bytes(
                slot.try_into()
                    .map_err(|_| PeError::Malformed("truncated TLS callback slot".into()))?,
            );
            if va == 0 {
                terminated = true;
                break;
            }
            callback_rvas.push(va_to_rva(va, image_base, size_of_image)?);
        }
        if !terminated {
            return Err(PeError::Malformed(format!(
                "TLS callback array has no terminator within {MAX_TLS_CALLBACKS} slots"
            )));
        }
    }
    Ok(Some(TlsInfo {
        directory_rva,
        callbacks_va,
        callback_rvas,
    }))
}

fn va_to_rva(va: u64, image_base: u64, size_of_image: u32) -> Result<u32, PeError> {
    va.checked_sub(image_base)
        .and_then(|rva| u32::try_from(rva).ok())
        .filter(|&rva| rva != 0 && rva < size_of_image)
        .ok_or_else(|| PeError::Malformed(format!("VA 0x{va:x} is outside the image")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test binary itself is a real MSVC-linked PE32+ image.
    fn own_image() -> Vec<u8> {
        std::fs::read(std::env::current_exe().unwrap()).unwrap()
    }

    #[test]
    fn parses_own_test_binary() {
        let info = ImageInfo::parse(&own_image()).unwrap();
        assert_eq!(info.machine, MACHINE_AMD64);
        assert!(!info.is_dll());
        assert!(info.entry_rva != 0);
        assert!(info.has_exception_table, "x64 images always carry .pdata");
        assert!(info.sections.iter().any(|s| s.name.starts_with(".text")));
        let kernel32 = info
            .imports
            .iter()
            .find(|m| m.dll.eq_ignore_ascii_case("kernel32.dll"))
            .expect("Rust std imports kernel32");
        assert!(kernel32.entries.iter().all(|e| e.iat_slot_rva != 0));
        // Rust std uses static TLS, so a TLS directory must be present (its
        // callback array may legitimately be empty).
        assert!(info.tls.is_some());
    }

    #[test]
    fn rva_to_file_offset_maps_entry_point() {
        let data = own_image();
        let info = ImageInfo::parse(&data).unwrap();
        let off = info.rva_to_file_offset(info.entry_rva).unwrap() as usize;
        assert!(off < data.len());
    }

    #[test]
    fn rva_to_file_offset_rejects_offsets_past_4_gib() {
        let mut info = ImageInfo::parse(&own_image()).unwrap();
        let rva = info.sections[0].rva + 0x20;
        assert!(info.rva_to_file_offset(rva).is_some());
        // Used to overflow (a panic in debug builds, a wrong offset in
        // release ones).
        info.sections[0].file_offset = u32::MAX - 0x10;
        assert_eq!(info.rva_to_file_offset(rva), None);
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(ImageInfo::parse(b"").is_err());
        assert!(ImageInfo::parse(b"MZ not really").is_err());
        let mut truncated = own_image();
        truncated.truncate(0x200);
        assert!(ImageInfo::parse(&truncated).is_err());
    }

    #[test]
    fn synthetic_mutations_and_truncations_never_panic() {
        let original = tls_fixture();
        for length in (0..=original.len()).step_by(17) {
            assert!(ImageInfo::parse(&original[..length]).is_err());
        }
        let mut state = 0x4d59_5df4_d0f3_3173u64;
        for case in 0..512 {
            let mut data = original.clone();
            for _ in 0..1 + case % 8 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let at = state as usize % data.len();
                data[at] ^= (state >> 32) as u8;
            }
            let _ = ImageInfo::parse(&data);
        }
    }

    #[test]
    fn rejects_iat_outside_image() {
        let mut data = own_image();
        let dd = layout::data_directory_offset(&data, dir::IMPORT).unwrap();
        let import_rva = layout::read_u32(&data, dd).unwrap();
        let desc = ImageInfo::parse(&data)
            .unwrap()
            .rva_to_file_offset(import_rva)
            .unwrap() as usize;
        // First descriptor's FirstThunk, at the 4 GiB limit: used to overflow.
        data[desc + 16..desc + 20].copy_from_slice(&0xFFFF_FFF8u32.to_le_bytes());
        assert!(matches!(
            ImageInfo::parse(&data),
            Err(PeError::Malformed(_))
        ));
    }
    /// A minimal PE32+ image: one section at RVA 0x1000 holding `body`, with
    /// the export directory (RVA 0x1000, 0x80 bytes) pointing at it.
    fn synthetic_image(body: &[u8]) -> Vec<u8> {
        let mut d = vec![0u8; 0x200];
        d[0..2].copy_from_slice(b"MZ");
        d[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        d[0x40..0x44].copy_from_slice(b"PE\0\0");
        d[0x44..0x46].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
        d[0x46..0x48].copy_from_slice(&1u16.to_le_bytes()); // sections
        d[0x54..0x56].copy_from_slice(&240u16.to_le_bytes()); // optional header size
        d[0x56..0x58].copy_from_slice(&0x2022u16.to_le_bytes()); // DLL, large address aware
        let opt = 0x58;
        d[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        d[opt + 24..opt + 32].copy_from_slice(&0x1_8000_0000u64.to_le_bytes());
        d[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        d[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        d[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        d[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        d[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        d[opt + 112..opt + 116].copy_from_slice(&0x1000u32.to_le_bytes());
        d[opt + 116..opt + 120].copy_from_slice(&0x80u32.to_le_bytes());
        let sec = opt + 240;
        d[sec..sec + 6].copy_from_slice(b".edata");
        d[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes()); // virtual size
        d[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        d[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes()); // raw size
        d[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes()); // raw offset
        d.extend_from_slice(body);
        d.resize(0x400, 0);
        d
    }

    #[test]
    fn rejects_section_extending_beyond_file() {
        // Create a synthetic PE image.
        let mut data = synthetic_image(&vec![0u8; 0x200]);

        // Remove the export directory to isolate section validation.
        let opt = 0x58;
        data[opt + 112..opt + 120].fill(0);

        // Verify the baseline PE is accepted.
        assert!(
            ImageInfo::parse(&data).is_ok(),
            "baseline synthetic image must be valid"
        );

        // The section header starts after the 240-byte optional header.
        let sec = opt + 240;

        // Declare 4096 bytes of raw section data.
        // The actual file contains only 1024 bytes.
        data[sec + 16..sec + 20].copy_from_slice(&0x1000u32.to_le_bytes());

        // Investigate whether the parser rejects this malformed image.
        assert!(
            ImageInfo::parse(&data).is_err(),
            "section extends beyond physical file bounds"
        );
    }

    #[test]
    fn accepts_section_ending_at_file_boundary() {
        let mut data = synthetic_image(&vec![0u8; 0x200]);

        // Disable the export directory to isolate section validation.
        let opt = 0x58;
        data[opt + 112..opt + 120].fill(0);

        // Raw section: offset 0x200 + size 0x200 = file length 0x400.
        let info = ImageInfo::parse(&data);

        assert!(
            info.is_ok(),
            "section ending exactly at EOF should be accepted"
        );
    }

    #[test]
    fn accepts_section_with_zero_raw_size() {
        let mut data = synthetic_image(&vec![0u8; 0x200]);

        // Disable the export directory.
        let opt = 0x58;
        data[opt + 112..opt + 120].fill(0);

        // Section header begins after the optional header.
        let sec = opt + 240;

        // A section may occupy virtual memory without having raw data.
        data[sec + 16..sec + 20].copy_from_slice(&0u32.to_le_bytes());

        let info = ImageInfo::parse(&data);

        assert!(
            info.is_ok(),
            "section with zero raw size should be accepted"
        );
    }

    #[test]
    fn unused_export_slots_are_not_exports() {
        // Ordinal base 1; three address slots: "alpha", an unused hole (0),
        // and "gamma". The Windows loader treats address 0 as "not exported".
        let mut body = vec![0u8; 0x100];
        let put32 =
            |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put32(&mut body, 12, 0x1040); // name of the DLL
        put32(&mut body, 16, 1); // ordinal base
        put32(&mut body, 20, 3); // number of functions
        put32(&mut body, 24, 2); // number of names
        put32(&mut body, 28, 0x1028); // address table
        put32(&mut body, 32, 0x1034); // name pointer table
        put32(&mut body, 36, 0x103C); // name ordinal table
        put32(&mut body, 0x28, 0x1200);
        put32(&mut body, 0x2C, 0);
        put32(&mut body, 0x30, 0x1204);
        put32(&mut body, 0x34, 0x1044);
        put32(&mut body, 0x38, 0x104A);
        body[0x3C..0x3E].copy_from_slice(&0u16.to_le_bytes());
        body[0x3E..0x40].copy_from_slice(&2u16.to_le_bytes());
        body[0x40..0x44].copy_from_slice(b"t.dl");
        body[0x44..0x4A].copy_from_slice(b"alpha\0");
        body[0x4A..0x50].copy_from_slice(b"gamma\0");

        let info = ImageInfo::parse(&synthetic_image(&body)).unwrap();
        let exports: Vec<_> = info
            .exports
            .iter()
            .map(|e| (e.name.as_deref(), e.ordinal, e.rva))
            .collect();
        assert_eq!(
            exports,
            [
                (Some("alpha"), 1, Some(0x1200)),
                (Some("gamma"), 3, Some(0x1204))
            ]
        );
    }

    #[test]
    fn every_name_of_a_shared_ordinal_survives() {
        // Two names for address slot 0, one for slot 1. The PE-specific
        // export table keeps only one name per slot, so "alpha" would be
        // lost; the generic iterator keeps both.
        let mut body = vec![0u8; 0x100];
        let put32 =
            |b: &mut Vec<u8>, at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put32(&mut body, 12, 0x1040); // name of the DLL
        put32(&mut body, 16, 1); // ordinal base
        put32(&mut body, 20, 2); // number of functions
        put32(&mut body, 24, 3); // number of names
        put32(&mut body, 28, 0x1028); // address table
        put32(&mut body, 32, 0x1034); // name pointer table
        put32(&mut body, 36, 0x1044); // name ordinal table
        put32(&mut body, 0x28, 0x1200);
        put32(&mut body, 0x2C, 0x1204);
        put32(&mut body, 0x34, 0x1050);
        put32(&mut body, 0x38, 0x1056);
        put32(&mut body, 0x3C, 0x105C);
        body[0x40..0x46].copy_from_slice(b"t.dll\0");
        body[0x44..0x46].copy_from_slice(&0u16.to_le_bytes());
        body[0x46..0x48].copy_from_slice(&0u16.to_le_bytes());
        body[0x48..0x4A].copy_from_slice(&1u16.to_le_bytes());
        body[0x50..0x56].copy_from_slice(b"alpha\0");
        body[0x56..0x5B].copy_from_slice(b"beta\0");
        body[0x5C..0x62].copy_from_slice(b"gamma\0");

        let info = ImageInfo::parse(&synthetic_image(&body)).unwrap();
        let exports: Vec<_> = info
            .exports
            .iter()
            .map(|e| (e.name.as_deref(), e.ordinal, e.rva))
            .collect();
        assert_eq!(
            exports,
            [
                (Some("alpha"), 1, Some(0x1200)),
                (Some("beta"), 1, Some(0x1200)),
                (Some("gamma"), 2, Some(0x1204)),
            ]
        );
    }

    const SYNTH_RVA: u32 = 0x1000;
    const SYNTH_RAW: usize = 0x200;
    const SYNTH_BASE: u64 = 0x1_8000_0000;
    const SYNTH_IMAGE_SIZE: u32 = 0x1_0000;
    const OPTIONAL_HEADER: usize = 0x58;
    const SECTION_HEADER: usize = OPTIONAL_HEADER + 240;

    /// A directory-free AMD64 PE32+ with one `.rdata` section. Tests add only
    /// the structures they need, so malformed cases stay isolated.
    fn empty_image(body_len: usize) -> Vec<u8> {
        let mut data = vec![0; SYNTH_RAW + body_len];
        data[..2].copy_from_slice(b"MZ");
        data[layout::DOS_E_LFANEW..layout::DOS_E_LFANEW + 4]
            .copy_from_slice(&0x40u32.to_le_bytes());
        data[0x40..0x44].copy_from_slice(b"PE\0\0");
        data[0x44..0x46].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
        data[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        data[0x48..0x4C].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        data[0x54..0x56].copy_from_slice(&240u16.to_le_bytes());
        data[0x56..0x58].copy_from_slice(&0x2022u16.to_le_bytes());

        let opt = OPTIONAL_HEADER;
        data[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        data[opt + 16..opt + 20].copy_from_slice(&0x1100u32.to_le_bytes());
        data[opt + 24..opt + 32].copy_from_slice(&SYNTH_BASE.to_le_bytes());
        data[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        data[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        data[opt + 56..opt + 60].copy_from_slice(&SYNTH_IMAGE_SIZE.to_le_bytes());
        data[opt + 60..opt + 64].copy_from_slice(&(SYNTH_RAW as u32).to_le_bytes());
        data[opt + 68..opt + 70].copy_from_slice(&layout::subsystem::WINDOWS_CUI.to_le_bytes());
        data[opt + 72..opt + 80].copy_from_slice(&0x100_0000u64.to_le_bytes());
        data[opt + 80..opt + 88].copy_from_slice(&0x2000u64.to_le_bytes());
        data[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());

        let sec = SECTION_HEADER;
        data[sec..sec + 6].copy_from_slice(b".rdata");
        data[sec + 8..sec + 12].copy_from_slice(&(body_len as u32).to_le_bytes());
        data[sec + 12..sec + 16].copy_from_slice(&SYNTH_RVA.to_le_bytes());
        data[sec + 16..sec + 20].copy_from_slice(&(body_len as u32).to_le_bytes());
        data[sec + 20..sec + 24].copy_from_slice(&(SYNTH_RAW as u32).to_le_bytes());
        data[sec + 36..sec + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes());
        data
    }

    fn synth_offset(rva: u32) -> usize {
        SYNTH_RAW + usize::try_from(rva - SYNTH_RVA).unwrap()
    }

    fn put_u16(data: &mut [u8], rva: u32, value: u16) {
        let at = synth_offset(rva);
        data[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(data: &mut [u8], rva: u32, value: u32) {
        let at = synth_offset(rva);
        data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(data: &mut [u8], rva: u32, value: u64) {
        let at = synth_offset(rva);
        data[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_bytes(data: &mut [u8], rva: u32, value: &[u8]) {
        let at = synth_offset(rva);
        data[at..at + value.len()].copy_from_slice(value);
    }

    fn set_directory(data: &mut [u8], index: usize, rva: u32, size: u32) {
        let at = layout::data_directory_offset(data, index).unwrap();
        data[at..at + 4].copy_from_slice(&rva.to_le_bytes());
        data[at + 4..at + 8].copy_from_slice(&size.to_le_bytes());
    }

    fn assert_malformed_at(data: &[u8], line: u32) {
        let result = ImageInfo::parse(data);
        assert!(
            matches!(result, Err(PeError::Malformed(_))),
            "expected Malformed at test line {line} for {} bytes, got {result:?}",
            data.len()
        );
    }

    fn assert_malformed(data: &[u8]) {
        let result = ImageInfo::parse(data);
        assert!(
            matches!(result, Err(PeError::Malformed(_))),
            "expected Malformed for {} bytes, got {result:?}",
            data.len()
        );
    }

    fn import_fixture(delay: bool) -> Vec<u8> {
        let mut data = empty_image(0x200);
        if delay {
            set_directory(&mut data, dir::DELAY_IMPORT, 0x1000, 32);
            put_u32(&mut data, 0x1000, pe::IMAGE_DELAYLOAD_RVA_BASED); // attributes
            put_u32(&mut data, 0x1004, 0x1040); // DLL name
            put_u32(&mut data, 0x1008, 0); // module handle slot
            put_u32(&mut data, 0x100C, 0x10C0); // IAT
            put_u32(&mut data, 0x1010, 0x1080); // INT
        // The null descriptor at 0x1020 is already present.
        } else {
            set_directory(&mut data, dir::IMPORT, 0x1000, 20);
            put_u32(&mut data, 0x1000, 0x1080); // INT
            put_u32(&mut data, 0x100C, 0x1040); // DLL name
            put_u32(&mut data, 0x1010, 0x10C0); // IAT
            // The null descriptor at 0x1014 is already present.
        }
        put_bytes(&mut data, 0x1040, b"alpha.dll\0");
        put_u64(&mut data, 0x1080, 0x1100); // named thunk
        put_u64(&mut data, 0x1088, pe::IMAGE_ORDINAL_FLAG64 | 7);
        put_u64(&mut data, 0x1090, 0); // INT terminator
        put_u16(&mut data, 0x1100, 3); // hint
        put_bytes(&mut data, 0x1102, b"Named\0");
        data
    }

    #[test]
    fn synthetic_headers_sections_and_flags_are_reported() {
        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::BASERELOC, 0x1200, 4);
        set_directory(&mut data, dir::EXCEPTION, 0x1210, 4);
        set_directory(&mut data, dir::LOAD_CONFIG, 0x1220, 4);
        let info = ImageInfo::parse(&data).unwrap();

        assert_eq!(info.machine, MACHINE_AMD64);
        assert_eq!(info.timestamp, 0x1234_5678);
        assert_eq!(info.subsystem, layout::subsystem::WINDOWS_CUI);
        assert_eq!(info.subsystem_name(), "windows-cui");
        assert_eq!(info.image_base, SYNTH_BASE);
        assert_eq!(info.size_of_image, SYNTH_IMAGE_SIZE);
        assert_eq!(info.entry_rva, 0x1100);
        assert_eq!(info.stack_reserve, 0x100_0000);
        assert_eq!(info.stack_commit, 0x2000);
        assert!(info.is_dll());
        assert_eq!(crate::FILE_DLL, layout::file_flags::DLL);
        assert!(info.has_relocations);
        assert!(info.has_exception_table);
        assert!(info.has_load_config);
        assert_eq!(info.sections.len(), 1);
        assert_eq!(info.sections[0].name, ".rdata");
        assert_eq!(info.sections[0].characteristics, 0x4000_0040);

        data[0x56..0x58].copy_from_slice(&0x0023u16.to_le_bytes());
        let info = ImageInfo::parse(&data).unwrap();
        assert!(!info.is_dll());
        assert!(!info.has_relocations);
        for (subsystem, name) in [
            (layout::subsystem::WINDOWS_GUI, "windows-gui"),
            (layout::subsystem::XBOX, "xbox"),
            (layout::subsystem::XBOX_CODE_CATALOG, "xbox-code-catalog"),
            (0, "other"),
        ] {
            data[OPTIONAL_HEADER + 68..OPTIONAL_HEADER + 70]
                .copy_from_slice(&subsystem.to_le_bytes());
            assert_eq!(ImageInfo::parse(&data).unwrap().subsystem_name(), name);
        }
    }

    #[test]
    fn rva_mapping_uses_only_file_backed_virtual_bytes() {
        let mut data = empty_image(0x200);
        data[SECTION_HEADER + 8..SECTION_HEADER + 12].copy_from_slice(&0x100u32.to_le_bytes()); // virtual size
        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(info.rva_to_file_offset(0x1000), Some(0x200));
        assert_eq!(info.rva_to_file_offset(0x10FF), Some(0x2FF));
        assert_eq!(
            info.rva_to_file_offset(0x1100),
            None,
            "raw padding is not virtual data"
        );
        assert_eq!(info.rva_to_file_offset(0x0FFF), None);
        assert_eq!(info.rva_to_file_offset(0x1200), None);

        data[SECTION_HEADER + 16..SECTION_HEADER + 20].copy_from_slice(&0u32.to_le_bytes());
        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(
            info.rva_to_file_offset(0x1000),
            None,
            "BSS has no file bytes"
        );
    }

    #[test]
    fn unsupported_images_are_distinct_from_malformed_ones() {
        let mut pe32 = empty_image(0x200);
        pe32[OPTIONAL_HEADER..OPTIONAL_HEADER + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        assert!(matches!(
            ImageInfo::parse(&pe32),
            Err(PeError::Unsupported(message)) if message.contains("PE32+")
        ));

        let mut arm64 = empty_image(0x200);
        arm64[0x44..0x46].copy_from_slice(&0xAA64u16.to_le_bytes());
        assert!(matches!(
            ImageInfo::parse(&arm64),
            Err(PeError::Unsupported(message)) if message.contains("AMD64")
        ));

        assert_malformed(b"");
        assert_malformed(b"MZ not really");
    }

    #[test]
    fn every_truncated_header_boundary_is_malformed() {
        let full = empty_image(0x200);
        for cut in [
            0, 1, 2, 0x3B, 0x3C, 0x3F, 0x40, 0x43, 0x44, 0x53, 0x54, 0x55, 0x57, 0x58, 0x59, 0x187,
            0x188, 0x1B7, 0x1B8, 0x1FF, 0x200, 0x3FF,
        ] {
            assert_malformed(&full[..cut]);
        }
    }

    #[test]
    fn invalid_image_and_section_ranges_are_malformed() {
        let mut data = empty_image(0x200);
        data[OPTIONAL_HEADER + 56..OPTIONAL_HEADER + 60].copy_from_slice(&0u32.to_le_bytes());
        assert_malformed(&data);

        let mut data = empty_image(0x200);
        data[OPTIONAL_HEADER + 24..OPTIONAL_HEADER + 32]
            .copy_from_slice(&(u64::MAX - 0x10).to_le_bytes());
        assert_malformed(&data);

        let mut data = empty_image(0x200);
        data[SECTION_HEADER + 16..SECTION_HEADER + 20].copy_from_slice(&0u32.to_le_bytes());
        data[SECTION_HEADER + 8..SECTION_HEADER + 12]
            .copy_from_slice(&(SYNTH_IMAGE_SIZE - 0x1000 + 1).to_le_bytes());
        assert_malformed(&data);

        let mut data = empty_image(0x200);
        data[SECTION_HEADER + 20..SECTION_HEADER + 24]
            .copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        data[SECTION_HEADER + 16..SECTION_HEADER + 20].copy_from_slice(&0x20u32.to_le_bytes());
        assert_malformed(&data);
    }

    #[test]
    fn rva_directories_are_checked_but_security_uses_a_file_offset() {
        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::EXCEPTION, 0xFFFF_FFF0, 0x20);
        assert_malformed(&data);

        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::SECURITY, 0xFFFF_FFF0, 0x20);
        assert!(ImageInfo::parse(&data).is_ok());
    }

    #[test]
    fn imports_keep_names_hints_ordinals_and_iat_slots() {
        let info = ImageInfo::parse(&import_fixture(false)).unwrap();
        assert_eq!(info.imports.len(), 1);
        assert_eq!(info.imports[0].dll, "alpha.dll");
        assert_eq!(info.import_count(), 2);
        assert_eq!(
            info.imports[0].entries,
            [
                ImportEntry {
                    symbol: ImportSymbol::Name {
                        hint: 3,
                        name: "Named".into()
                    },
                    iat_slot_rva: 0x10C0,
                },
                ImportEntry {
                    symbol: ImportSymbol::Ordinal(7),
                    iat_slot_rva: 0x10C8,
                },
            ]
        );
    }

    #[test]
    fn imports_fall_back_to_the_iat_when_original_first_thunk_is_zero() {
        let mut data = import_fixture(false);
        put_u32(&mut data, 0x1000, 0); // OriginalFirstThunk
        put_u64(&mut data, 0x10C0, 0x1100);
        put_u64(&mut data, 0x10C8, pe::IMAGE_ORDINAL_FLAG64 | 7);
        put_u64(&mut data, 0x10D0, 0);
        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(info.import_count(), 2);
        assert_eq!(info.imports[0].entries[0].iat_slot_rva, 0x10C0);
    }

    #[test]
    fn malformed_import_tables_are_rejected() {
        let mut data = import_fixture(false);
        put_u32(&mut data, 0x1010, 0); // FirstThunk
        assert_malformed(&data);

        let mut data = import_fixture(false);
        put_u32(&mut data, 0x1010, 0xFFFF_FFF8); // IAT end wraps u32
        assert_malformed(&data);

        let mut data = import_fixture(false);
        put_u64(&mut data, 0x1080, 0x3000); // hint/name outside sections
        assert_malformed(&data);

        let mut data = import_fixture(false);
        let start = synth_offset(0x1080);
        let end = synth_offset(0x1200);
        for at in (start..end).step_by(8) {
            data[at..at + 8].copy_from_slice(&(pe::IMAGE_ORDINAL_FLAG64 | 1).to_le_bytes());
        }
        assert_malformed(&data);

        let mut data = import_fixture(false);
        let start = synth_offset(0x1040);
        let end = synth_offset(0x1200);
        data[start..end].fill(b'x');
        assert_malformed(&data);
    }

    #[test]
    fn delay_imports_support_rva_and_legacy_va_descriptors() {
        for legacy in [false, true] {
            let mut data = import_fixture(true);
            if legacy {
                let legacy_base = 0x1000_0000u32;
                data[OPTIONAL_HEADER + 24..OPTIONAL_HEADER + 32]
                    .copy_from_slice(&u64::from(legacy_base).to_le_bytes());
                put_u32(&mut data, 0x1000, 0); // attributes: VA-based
                put_u32(&mut data, 0x1004, legacy_base + 0x1040);
                put_u32(&mut data, 0x100C, legacy_base + 0x10C0);
                put_u32(&mut data, 0x1010, legacy_base + 0x1080);
            }
            let info = ImageInfo::parse(&data).unwrap();
            assert_eq!(info.delay_imports.len(), 1);
            assert_eq!(info.delay_imports[0].dll, "alpha.dll");
            assert_eq!(info.delay_imports[0].entries.len(), 2);
            assert_eq!(info.delay_imports[0].entries[0].iat_slot_rva, 0x10C0);
            assert_eq!(
                info.delay_imports[0].entries[0].symbol,
                ImportSymbol::Name {
                    hint: 3,
                    name: "Named".into()
                }
            );
        }
    }

    #[test]
    fn imports_may_place_descriptors_thunks_and_names_in_different_sections() {
        let mut data = empty_image(0x400);
        data[0x46..0x48].copy_from_slice(&2u16.to_le_bytes());
        data[OPTIONAL_HEADER + 56..OPTIONAL_HEADER + 60].copy_from_slice(&0x4000u32.to_le_bytes());
        data[SECTION_HEADER + 8..SECTION_HEADER + 12].copy_from_slice(&0x200u32.to_le_bytes());
        data[SECTION_HEADER + 16..SECTION_HEADER + 20].copy_from_slice(&0x200u32.to_le_bytes());
        let second = SECTION_HEADER + 40;
        data[second..second + 6].copy_from_slice(b".names");
        data[second + 8..second + 12].copy_from_slice(&0x200u32.to_le_bytes());
        data[second + 12..second + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        data[second + 16..second + 20].copy_from_slice(&0x200u32.to_le_bytes());
        data[second + 20..second + 24].copy_from_slice(&0x400u32.to_le_bytes());
        data[second + 36..second + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes());

        fn two_offset(rva: u32) -> usize {
            if rva < 0x2000 {
                SYNTH_RAW + usize::try_from(rva - 0x1000).unwrap()
            } else {
                0x400 + usize::try_from(rva - 0x2000).unwrap()
            }
        }
        fn two_put_u32(data: &mut [u8], rva: u32, value: u32) {
            let at = two_offset(rva);
            data[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn two_put_u64(data: &mut [u8], rva: u32, value: u64) {
            let at = two_offset(rva);
            data[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        set_directory(&mut data, dir::IMPORT, 0x1000, 20);
        two_put_u32(&mut data, 0x1000, 0x2080); // INT in the second section
        two_put_u32(&mut data, 0x100C, 0x2040); // DLL name in the second section
        two_put_u32(&mut data, 0x1010, 0x1040); // IAT in the first section
        let at = two_offset(0x2040);
        data[at..at + 10].copy_from_slice(b"split.dll\0");
        two_put_u64(&mut data, 0x2080, 0x2100);
        two_put_u64(&mut data, 0x2088, 0);
        let at = two_offset(0x2100);
        data[at..at + 2].copy_from_slice(&9u16.to_le_bytes());
        data[at + 2..at + 8].copy_from_slice(b"Split\0");

        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(info.imports[0].dll, "split.dll");
        assert_eq!(
            info.imports[0].entries[0].symbol,
            ImportSymbol::Name {
                hint: 9,
                name: "Split".into()
            }
        );
        assert_eq!(info.imports[0].entries[0].iat_slot_rva, 0x1040);
    }

    fn forwarded_export_fixture() -> Vec<u8> {
        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::EXPORT, 0x1000, 0x80);
        put_u32(&mut data, 0x100C, 0x1028); // export DLL name
        put_u32(&mut data, 0x1010, 10); // ordinal base
        put_u32(&mut data, 0x1014, 2); // number of address slots
        put_u32(&mut data, 0x1018, 2); // number of named aliases
        put_u32(&mut data, 0x101C, 0x1030); // address table
        put_u32(&mut data, 0x1020, 0x1038); // name pointer table
        put_u32(&mut data, 0x1024, 0x1040); // ordinal table
        put_u32(&mut data, 0x1030, 0x104C); // forwarded by name
        put_u32(&mut data, 0x1034, 0x1060); // forwarded by ordinal
        put_u32(&mut data, 0x1038, 0x1044); // "Fwd"
        put_u32(&mut data, 0x103C, 0x1048); // "Ord"
        put_u16(&mut data, 0x1040, 0);
        put_u16(&mut data, 0x1042, 1);
        put_bytes(&mut data, 0x1044, b"Fwd\0");
        put_bytes(&mut data, 0x1048, b"Ord\0");
        put_bytes(&mut data, 0x1028, b"t.dll\0");
        put_bytes(&mut data, 0x104C, b"other.dll.Target\0");
        put_bytes(&mut data, 0x1060, b"other.dll.#42\0");
        data
    }

    #[test]
    fn forwarded_exports_preserve_names_ordinals_aliases_and_zero_holes() {
        let mut data = forwarded_export_fixture();
        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(
            info.exports,
            [
                ExportInfo {
                    name: Some("Fwd".into()),
                    ordinal: 10,
                    rva: None,
                    forward: Some("other.dll.Target".into()),
                },
                ExportInfo {
                    name: Some("Ord".into()),
                    ordinal: 11,
                    rva: None,
                    forward: Some("other.dll.#42".into()),
                },
            ]
        );

        // Aliases retain their individual names even when they share an RVA.
        put_u32(&mut data, 0x1034, 0x104C);
        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(info.exports.len(), 2);
        assert_eq!(info.exports[0].rva, info.exports[1].rva);
        assert_eq!(info.exports[0].forward, info.exports[1].forward);

        // A zero function address is a hole, not an export.
        put_u32(&mut data, 0x1030, 0);
        let info = ImageInfo::parse(&data).unwrap();
        assert_eq!(info.exports.len(), 1);
        assert_eq!(info.exports[0].name.as_deref(), Some("Ord"));
    }

    #[test]
    fn malformed_export_tables_and_forwarders_are_rejected() {
        let mut data = forwarded_export_fixture();
        put_u32(&mut data, 0x1030, 0x1_0000); // local address outside the image
        assert_malformed(&data);

        let mut data = forwarded_export_fixture();
        put_bytes(&mut data, 0x104C, b"NoDot\0\0\0\0\0");
        assert_malformed(&data);

        let mut data = forwarded_export_fixture();
        put_bytes(&mut data, 0x104C, b".Target\0\0\0\0\0\0");
        assert_malformed(&data);

        let mut data = forwarded_export_fixture();
        put_u16(&mut data, 0x1040, 2); // outside the two-slot function table
        assert_malformed(&data);

        let mut data = forwarded_export_fixture();
        set_directory(&mut data, dir::EXPORT, 0x2000, 0x80); // no containing section
        assert_malformed(&data);
    }

    fn tls_fixture() -> Vec<u8> {
        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::TLS, 0x1000, 40);
        put_u64(&mut data, 0x1000, SYNTH_BASE + 0x1180); // StartAddressOfRawData
        put_u64(&mut data, 0x1008, SYNTH_BASE + 0x1190); // EndAddressOfRawData
        put_u64(&mut data, 0x1010, SYNTH_BASE + 0x1184); // AddressOfIndex
        put_u64(&mut data, 0x1018, SYNTH_BASE + 0x1080); // AddressOfCallBacks
        put_u32(&mut data, 0x1020, 0); // SizeOfZeroFill
        put_u32(&mut data, 0x1024, 0); // Characteristics
        put_u64(&mut data, 0x1080, SYNTH_BASE + 0x1180);
        put_u64(&mut data, 0x1088, SYNTH_BASE + 0x1190);
        put_u64(&mut data, 0x1090, 0);
        data
    }

    #[test]
    fn tls_callbacks_are_read_as_an_exact_va_array() {
        let info = ImageInfo::parse(&tls_fixture()).unwrap();
        let tls = info.tls.unwrap();
        assert_eq!(tls.directory_rva, 0x1000);
        assert_eq!(tls.callbacks_va, SYNTH_BASE + 0x1080);
        assert_eq!(tls.callback_rvas, vec![0x1180, 0x1190]);

        let mut data = tls_fixture();
        put_u64(&mut data, 0x1018, 0);
        assert!(
            ImageInfo::parse(&data)
                .unwrap()
                .tls
                .unwrap()
                .callback_rvas
                .is_empty()
        );

        let mut data = tls_fixture();
        put_u64(&mut data, 0x1080, 0);
        let tls = ImageInfo::parse(&data).unwrap().tls.unwrap();
        assert!(tls.callback_rvas.is_empty());
    }

    #[test]
    fn malformed_tls_directories_and_callback_arrays_are_rejected() {
        let mut data = tls_fixture();
        set_directory(&mut data, dir::TLS, 0x1000, 39);
        assert_malformed_at(&data, line!());

        let mut data = tls_fixture();
        set_directory(&mut data, dir::TLS, 0x2000, 40);
        assert_malformed_at(&data, line!());

        let mut data = tls_fixture();
        put_u64(&mut data, 0x1018, SYNTH_BASE - 1); // VA underflow
        assert_malformed_at(&data, line!());

        let mut data = tls_fixture();
        put_u64(&mut data, 0x1018, SYNTH_BASE + SYNTH_IMAGE_SIZE as u64);
        assert_malformed_at(&data, line!());

        let mut data = tls_fixture();
        put_u64(&mut data, 0x1080, SYNTH_BASE - 1);
        assert_malformed_at(&data, line!());

        let mut data = tls_fixture();
        put_u64(&mut data, 0x1080, SYNTH_BASE + SYNTH_IMAGE_SIZE as u64);
        assert_malformed_at(&data, line!());

        let mut data = tls_fixture();
        let start = synth_offset(0x1080);
        let end = synth_offset(0x1200);
        for at in (start..end).step_by(8) {
            data[at..at + 8].copy_from_slice(&(SYNTH_BASE + 0x1180).to_le_bytes());
        }
        assert_malformed_at(&data, line!());

        // An array as long as the cap still requires a terminating zero slot.
        let mut data = empty_image(0x3080);
        set_directory(&mut data, dir::TLS, 0x1000, 40);
        put_u64(&mut data, 0x1018, SYNTH_BASE + 0x1080);
        for index in 0..MAX_TLS_CALLBACKS {
            put_u64(&mut data, 0x1080 + index as u32 * 8, SYNTH_BASE + 0x1180);
        }
        assert_malformed_at(&data, line!());

        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::TLS, 0x1000, 40);
        put_u64(&mut data, 0x1018, SYNTH_BASE + 0x11FC);
        let at = synth_offset(0x11FC);
        data[at..at + 4].copy_from_slice(&(SYNTH_BASE + 0x1180u64).to_le_bytes()[..4]);
        // Only four bytes remain in the section for a callback slot.
        assert_malformed_at(&data, line!());
    }

    fn codeview_fixture() -> Vec<u8> {
        let mut data = empty_image(0x200);
        set_directory(&mut data, dir::DEBUG, 0x1000, 28);
        put_u32(&mut data, 0x1004, 0x1234_5678);
        put_u32(&mut data, 0x100C, 2); // IMAGE_DEBUG_TYPE_CODEVIEW
        put_u32(&mut data, 0x1010, 45);
        put_u32(&mut data, 0x1014, 0x1040); // AddressOfRawData
        put_u32(&mut data, 0x1018, synth_offset(0x1040) as u32); // PointerToRawData
        put_bytes(&mut data, 0x1040, b"RSDS");
        let guid = [
            0x78, 0x56, 0x34, 0x12, 0xAB, 0xCD, 0xEF, 0x01, 2, 3, 4, 5, 6, 7, 8, 9,
        ];
        put_bytes(&mut data, 0x1044, &guid);
        put_u32(&mut data, 0x1054, 10); // age
        put_bytes(&mut data, 0x1058, b"C:\\synthetic\\x2x.pdb\0");
        data
    }

    #[test]
    fn codeview_guid_age_path_and_symbol_key_are_preserved() {
        let info = ImageInfo::parse(&codeview_fixture()).unwrap();
        let cv = info.codeview.unwrap();
        assert_eq!(
            cv.guid,
            [
                0x78, 0x56, 0x34, 0x12, 0xAB, 0xCD, 0xEF, 0x01, 2, 3, 4, 5, 6, 7, 8, 9
            ]
        );
        assert_eq!(cv.age, 10);
        assert_eq!(cv.pdb_path, "C:\\synthetic\\x2x.pdb");
        assert_eq!(cv.symbol_key(), "12345678CDAB01EF0203040506070809A");
    }

    #[test]
    fn malformed_codeview_data_is_rejected() {
        let mut data = codeview_fixture();
        put_u32(&mut data, 0x1018, 0xFFFF_FFF0); // PointerToRawData
        assert_malformed(&data);

        let mut data = codeview_fixture();
        put_u32(&mut data, 0x1010, 44); // missing the PDB path terminator
        assert_malformed(&data);

        let mut data = codeview_fixture();
        put_bytes(&mut data, 0x1040, b"NB10");
        put_u32(&mut data, 0x1044, 0); // offset
        put_u32(&mut data, 0x1048, 0x1234_5678); // signature/timestamp
        put_u32(&mut data, 0x104C, 7); // age
        put_bytes(&mut data, 0x1050, b"legacy\0");
        assert!(ImageInfo::parse(&data).unwrap().codeview.is_none());
    }
}
