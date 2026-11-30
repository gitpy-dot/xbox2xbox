//! COFF import libraries (`.lib`).
//!
//! An umbrella import library tells us which DLL provides each API that a
//! console title may link against. That is the map the runtime needs to
//! decide which of our implementations answers which import.
//!
//! Both short-format `IMPORT_OBJECT_HDR` members and long-format members are
//! decoded. Long-format imports are ordinary COFF objects: `.idata$5` holds
//! the import thunk, `.idata$6` holds a hint/name entry (or the DLL name in a
//! descriptor object), and the symbol table distinguishes code thunks from
//! data and constant aliases. Descriptor and null members contribute no
//! `dll!export` pair. Regular COFF objects and unrecognized layouts are
//! counted in [`ImportLibrary::other_members`].
//!
//! Ported from VIctory-7900XTX's `victory-pe` under GPL-3.0-or-later.

use std::collections::HashMap;

use object::LittleEndian as LE;
use object::pe;
use object::pe::ImportObjectHeader;
use object::read::archive::ArchiveFile;
use object::read::coff::{
    CoffFile, CoffSection, ImportFile, ImportName, ImportType, Symbol as CoffSymbol,
};
use object::read::{Object, ObjectSection, ObjectSymbol, SectionIndex, SymbolSection};

use crate::{ImportSymbol, PeError};

/// One `dll!export` pair described by an import library.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibImport {
    pub dll: String,
    pub export: ImportSymbol,
    pub kind: LibImportKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LibImportKind {
    Code,
    Data,
    Const,
}

/// Result of reading an import library.
#[derive(Debug, Default)]
pub struct ImportLibrary {
    pub imports: Vec<LibImport>,
    /// Members that are neither short-format imports nor recognized
    /// long-format import members. Regular COFF objects and unsupported
    /// layouts are counted, so a non-zero value means [`Self::imports`] may
    /// not be a complete inventory. Valid long-format descriptor, null and
    /// per-import members are decoded and are not counted here.
    pub other_members: usize,
}

const IDATA_SECTIONS: [&[u8]; 6] = [
    b".idata$2",
    b".idata$3",
    b".idata$4",
    b".idata$5",
    b".idata$6",
    b".idata$7",
];

type ArchiveMember<'a> = (&'a [u8], &'a [u8]);

enum LongMember {
    Import(LibImport),
    Structure,
    Other,
}

impl ImportLibrary {
    /// Parse short- and long-format import descriptors in a COFF archive.
    ///
    /// A malformed archive or malformed recognized import member is an
    /// error. Regular objects and unsupported member layouts are counted in
    /// [`Self::other_members`].
    pub fn parse(data: &[u8]) -> Result<Self, PeError> {
        let members = archive_members(data)?;
        let dll_sources = scan_dll_sources(&members);
        let descriptors = scan_descriptors(&members, &dll_sources);
        let mut lib = ImportLibrary::default();
        for (member_name, bytes) in members {
            match ImportFile::parse(bytes) {
                Ok(import) => {
                    // `ImportFile` validates the same header but does not expose
                    // the hint/ordinal field. Re-read it so named imports keep
                    // the hint supplied by the library instead of inventing 0.
                    let mut offset = 0;
                    let header = ImportObjectHeader::parse(bytes, &mut offset)?;
                    let dll = String::from_utf8_lossy(import.dll()).into_owned();
                    if dll.is_empty() {
                        return Err(PeError::Malformed(
                            "import member has an empty DLL name".into(),
                        ));
                    }
                    let export = match import.import() {
                        ImportName::Name(name) => {
                            if name.is_empty() {
                                return Err(PeError::Malformed(
                                    "import member has an empty export name".into(),
                                ));
                            }
                            ImportSymbol::Name {
                                hint: header.ordinal_or_hint.get(LE),
                                name: String::from_utf8_lossy(name).into_owned(),
                            }
                        }
                        ImportName::Ordinal(o) => ImportSymbol::Ordinal(o),
                    };
                    lib.imports.push(LibImport {
                        dll,
                        export,
                        kind: match import.import_type() {
                            ImportType::Code => LibImportKind::Code,
                            ImportType::Data => LibImportKind::Data,
                            ImportType::Const => LibImportKind::Const,
                        },
                    });
                }
                Err(error) => {
                    // A member beginning with the short-format signature is
                    // claiming to be an import descriptor. Treat its parse
                    // failure as malformed, not as an opaque regular object.
                    if bytes.starts_with(&[0, 0, 0xFF, 0xFF]) {
                        return Err(PeError::Malformed(format!(
                            "invalid short-format import member: {error}"
                        )));
                    }
                    match parse_long_member(bytes, member_name, &descriptors)? {
                        LongMember::Import(import) => lib.imports.push(import),
                        LongMember::Structure => {}
                        LongMember::Other => lib.other_members += 1,
                    }
                }
            }
        }
        lib.imports.sort();
        lib.imports.dedup();
        Ok(lib)
    }
}

fn archive_members(data: &[u8]) -> Result<Vec<ArchiveMember<'_>>, PeError> {
    let archive = ArchiveFile::parse(data)?;
    archive
        .members()
        .map(|member| {
            let member = member?;
            Ok((member.name(), member.data(data)?))
        })
        .collect()
}

fn invalid_long(message: impl Into<String>) -> PeError {
    PeError::Malformed(format!(
        "invalid long-format import member: {}",
        message.into()
    ))
}

fn has_idata_marker(bytes: &[u8]) -> bool {
    bytes.windows(7).any(|window| window == b".idata$")
}

fn idata_sections<'data, 'file>(
    file: &'file CoffFile<'data>,
    bytes: &[u8],
) -> Result<Option<Vec<CoffSection<'data, 'file>>>, PeError> {
    let mut sections = Vec::new();
    for section in file.sections() {
        match section.name_bytes() {
            Ok(name) if IDATA_SECTIONS.contains(&name) => sections.push(section),
            Ok(_) => {}
            Err(error) if has_idata_marker(bytes) => {
                return Err(invalid_long(format!("invalid section name: {error}")));
            }
            Err(_) => return Ok(None),
        }
    }
    if sections.is_empty() {
        Ok(None)
    } else {
        Ok(Some(sections))
    }
}

fn section_data<'data>(section: &CoffSection<'data, '_>) -> Result<&'data [u8], PeError> {
    section
        .data()
        .map_err(|error| invalid_long(format!("invalid section data: {error}")))
}

fn nul_terminated(data: &[u8]) -> Option<&[u8]> {
    data.iter()
        .position(|&byte| byte == 0)
        .map(|end| &data[..end])
}

fn required_string(data: &[u8], what: &str) -> Result<String, PeError> {
    let bytes = nul_terminated(data)
        .ok_or_else(|| invalid_long(format!("{what} is not NUL-terminated")))?;
    if bytes.is_empty() {
        return Err(invalid_long(format!("{what} is empty")));
    }
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn dll_from_section(section: &CoffSection<'_, '_>) -> Result<Option<String>, PeError> {
    if !section.coff_relocations()?.is_empty() {
        return Ok(None);
    }
    let Some(bytes) = nul_terminated(section_data(section)?) else {
        return Ok(None);
    };
    if bytes.is_empty() {
        Ok(None)
    } else {
        Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
    }
}

fn dll_from_member_name(name: &[u8]) -> Option<String> {
    let name = String::from_utf8_lossy(name);
    if !name.is_empty() && name.to_ascii_lowercase().ends_with(".dll") {
        Some(name.into_owned())
    } else {
        None
    }
}

fn external_definitions(
    file: &CoffFile<'_>,
    section: SectionIndex,
) -> Result<Vec<String>, PeError> {
    let mut names = Vec::new();
    for symbol in file.symbols() {
        let raw = symbol.coff_symbol();
        if !symbol.is_definition()
            || !matches!(
                raw.storage_class(),
                pe::IMAGE_SYM_CLASS_EXTERNAL | pe::IMAGE_SYM_CLASS_WEAK_EXTERNAL
            )
            || symbol.section() != SymbolSection::Section(section)
        {
            continue;
        }
        names.push(String::from_utf8_lossy(symbol.name_bytes()?).into_owned());
    }
    Ok(names)
}

fn relocation_symbol_name(
    file: &CoffFile<'_>,
    section: &CoffSection<'_, '_>,
    offset: u32,
) -> Result<Option<String>, PeError> {
    for relocation in section.coff_relocations()? {
        if relocation.virtual_address.get(LE) == offset {
            let symbol = file.symbol_by_index(relocation.symbol())?;
            return Ok(Some(
                String::from_utf8_lossy(symbol.name_bytes()?).into_owned(),
            ));
        }
    }
    Ok(None)
}

/// Index DLL-name definitions such as MinGW's `__<base>_iname` symbol in an
/// unrelocated `.idata$7` section. Microsoft and LLVM descriptor objects
/// usually carry the DLL directly in `.idata$6` instead.
fn scan_dll_sources(members: &[(&[u8], &[u8])]) -> HashMap<String, String> {
    let mut sources = HashMap::new();
    for (_, bytes) in members {
        let Ok(file) = CoffFile::parse(*bytes) else {
            continue;
        };
        let Ok(Some(sections)) = idata_sections(&file, bytes) else {
            continue;
        };
        for section in sections {
            if section.name_bytes().ok() != Some(b".idata$7".as_slice()) {
                continue;
            }
            let Ok(Some(dll)) = dll_from_section(&section) else {
                continue;
            };
            let Ok(names) = external_definitions(&file, section.index()) else {
                continue;
            };
            for name in names {
                sources.insert(name, dll.clone());
            }
        }
    }
    sources
}

/// Index the external descriptor symbols that per-import objects reference.
/// This also handles the indirect MinGW layout where the descriptor's Name
/// relocation targets a DLL-name symbol defined by another archive member.
fn scan_descriptors(
    members: &[(&[u8], &[u8])],
    dll_sources: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut descriptors = HashMap::new();
    for (member_name, bytes) in members {
        let Ok(file) = CoffFile::parse(*bytes) else {
            continue;
        };
        let Ok(Some(sections)) = idata_sections(&file, bytes) else {
            continue;
        };
        let Some(descriptor) = sections
            .iter()
            .find(|section| section.name_bytes().ok() == Some(b".idata$2".as_slice()))
        else {
            continue;
        };
        let dll = if let Some(name) = sections
            .iter()
            .find(|section| section.name_bytes().ok() == Some(b".idata$6".as_slice()))
        {
            section_data(name)
                .ok()
                .and_then(|data| required_string(data, "DLL name").ok())
        } else if let Some(name) = sections
            .iter()
            .find(|section| section.name_bytes().ok() == Some(b".idata$7".as_slice()))
        {
            dll_from_section(name).ok().flatten()
        } else {
            relocation_symbol_name(&file, descriptor, 12)
                .ok()
                .flatten()
                .and_then(|name| dll_sources.get(&name).cloned())
        }
        .or_else(|| dll_from_member_name(member_name));
        let Some(dll) = dll else {
            continue;
        };
        let Ok(names) = external_definitions(&file, descriptor.index()) else {
            continue;
        };
        for name in names {
            descriptors.insert(name, dll.clone());
        }
    }
    descriptors
}

fn hint_name(data: &[u8]) -> Result<ImportSymbol, PeError> {
    if data.len() < 2 {
        return Err(invalid_long("hint/name entry is shorter than its hint"));
    }
    let hint = u16::from_le_bytes([data[0], data[1]]);
    let name = &data[2..];
    let end = name
        .iter()
        .position(|&byte| byte == 0)
        .ok_or_else(|| invalid_long("export name is not NUL-terminated"))?;
    if end == 0 {
        return Err(invalid_long("export name is empty"));
    }
    Ok(ImportSymbol::Name {
        hint,
        name: String::from_utf8_lossy(&name[..end]).into_owned(),
    })
}

fn thunk_value(data: &[u8], pointer_size: usize) -> Result<u64, PeError> {
    match pointer_size {
        4 => data
            .first_chunk::<4>()
            .map(|bytes| u32::from_le_bytes(*bytes).into())
            .ok_or_else(|| invalid_long("import thunk is truncated")),
        8 => data
            .first_chunk::<8>()
            .map(|bytes| u64::from_le_bytes(*bytes))
            .ok_or_else(|| invalid_long("import thunk is truncated")),
        _ => Err(invalid_long("unsupported COFF pointer size")),
    }
}

fn ordinal_from_thunk(thunk: u64, pointer_size: usize) -> Result<Option<u16>, PeError> {
    let marker = 1_u64 << (pointer_size * 8 - 1);
    if thunk & marker == 0 {
        return Ok(None);
    }
    let ordinal = thunk & 0xffff;
    if ordinal == 0 || thunk != marker | ordinal {
        return Err(invalid_long("invalid ordinal import thunk"));
    }
    Ok(Some(ordinal as u16))
}

fn is_imp_symbol(name: &str) -> bool {
    let bytes = name.as_bytes();
    (bytes.starts_with(b"__imp_") || bytes.starts_with(b"_imp_"))
        && bytes.len() > b"__imp_".len().min(b"_imp_".len())
}

fn long_import_kind(
    file: &CoffFile<'_>,
    iat: &CoffSection<'_, '_>,
) -> Result<LibImportKind, PeError> {
    let iat_index = iat.index();
    let mut has_imp = false;
    let mut plain = Vec::new();
    for symbol in file.symbols() {
        let raw = symbol.coff_symbol();
        if !symbol.is_definition()
            || !matches!(
                raw.storage_class(),
                pe::IMAGE_SYM_CLASS_EXTERNAL | pe::IMAGE_SYM_CLASS_WEAK_EXTERNAL
            )
        {
            continue;
        }
        let name = String::from_utf8_lossy(symbol.name_bytes()?).into_owned();
        let SymbolSection::Section(index) = symbol.section() else {
            continue;
        };
        if index == iat_index && is_imp_symbol(&name) {
            if has_imp {
                return Err(invalid_long("multiple import address symbols"));
            }
            has_imp = true;
            continue;
        }
        let section = file.section_by_index(index)?;
        let executable = section
            .coff_section()
            .characteristics
            .get(LE)
            .contains(pe::IMAGE_SCN_MEM_EXECUTE);
        if index == iat_index || executable {
            plain.push((index, executable));
        }
    }
    if !has_imp {
        return Err(invalid_long("missing import address symbol"));
    }
    match plain.as_slice() {
        [] => Ok(LibImportKind::Data),
        [(_, true)] => Ok(LibImportKind::Code),
        [(index, false)] if *index == iat_index => Ok(LibImportKind::Const),
        _ => Err(invalid_long("ambiguous import symbol definitions")),
    }
}

fn dll_for_import(
    file: &CoffFile<'_>,
    sections: &[CoffSection<'_, '_>],
    member_name: &[u8],
    descriptors: &HashMap<String, String>,
) -> Result<String, PeError> {
    if let Some(section) = sections
        .iter()
        .find(|section| section.name_bytes().ok() == Some(b".idata$7".as_slice()))
        && let Some(dll) = dll_from_section(section)?
    {
        return Ok(dll);
    }
    for symbol in file.symbols() {
        let raw = symbol.coff_symbol();
        if !matches!(
            raw.storage_class(),
            pe::IMAGE_SYM_CLASS_EXTERNAL | pe::IMAGE_SYM_CLASS_WEAK_EXTERNAL
        ) || !matches!(symbol.section(), SymbolSection::Undefined)
        {
            continue;
        }
        let name = String::from_utf8_lossy(symbol.name_bytes()?).into_owned();
        if let Some(dll) = descriptors.get(&name) {
            return Ok(dll.clone());
        }
    }
    dll_from_member_name(member_name)
        .ok_or_else(|| invalid_long("import member has no resolvable DLL name"))
}

fn parse_long_member(
    bytes: &[u8],
    member_name: &[u8],
    descriptors: &HashMap<String, String>,
) -> Result<LongMember, PeError> {
    let file = match CoffFile::parse(bytes) {
        Ok(file) => file,
        Err(error) if has_idata_marker(bytes) => {
            return Err(invalid_long(format!("invalid COFF object: {error}")));
        }
        Err(_) => return Ok(LongMember::Other),
    };
    let Some(sections) = idata_sections(&file, bytes)? else {
        return Ok(LongMember::Other);
    };
    let section = |name: &[u8]| -> Result<Option<&CoffSection<'_, '_>>, PeError> {
        let mut found = sections
            .iter()
            .filter(|section| section.name_bytes().ok() == Some(name));
        let first = found.next();
        if found.next().is_some() {
            Err(invalid_long(format!(
                "duplicate {} section",
                String::from_utf8_lossy(name)
            )))
        } else {
            Ok(first)
        }
    };

    let idata2 = section(b".idata$2")?;
    let idata3 = section(b".idata$3")?;
    let idata4 = section(b".idata$4")?;
    let idata5 = section(b".idata$5")?;
    let idata6 = section(b".idata$6")?;
    let idata7 = section(b".idata$7")?;

    if let Some(descriptor) = idata2 {
        if section_data(descriptor)?.len() != 20 {
            return Err(invalid_long("import descriptor is not 20 bytes"));
        }
        let has_dll = if let Some(name) = idata6 {
            required_string(section_data(name)?, "DLL name").is_ok()
        } else if let Some(name) = idata7 {
            dll_from_section(name)?.is_some()
        } else {
            false
        };
        if !has_dll
            && dll_from_member_name(member_name).is_none()
            && !external_definitions(&file, descriptor.index())?
                .iter()
                .any(|name| descriptors.contains_key(name))
        {
            return Err(invalid_long("import descriptor has no DLL name"));
        }
        return Ok(LongMember::Structure);
    }

    if let Some(null_descriptor) = idata3 {
        let data = section_data(null_descriptor)?;
        if data.len() != 20 || data.iter().any(|&byte| byte != 0) {
            return Err(invalid_long("null import descriptor is not 20 zero bytes"));
        }
        return Ok(LongMember::Structure);
    }

    let Some(iat) = idata5 else {
        if let Some(tail) = idata7
            && dll_from_section(tail)?.is_some()
        {
            return Ok(LongMember::Structure);
        }
        return Err(invalid_long("unrecognized .idata section layout"));
    };

    let pointer_size = match file.architecture() {
        object::Architecture::X86_64 => 8,
        object::Architecture::I386 => 4,
        architecture => {
            return Err(invalid_long(format!(
                "unsupported COFF architecture {architecture:?}"
            )));
        }
    };
    let iat_data = section_data(iat)?;
    if iat_data.len() != pointer_size {
        return Err(invalid_long(format!(
            "import address table entry has the wrong size: got {}, expected {pointer_size}",
            iat_data.len()
        )));
    }
    let thunk = thunk_value(iat_data, pointer_size)?;
    if let Some(ilt) = idata4 {
        let ilt_data = section_data(ilt)?;
        if ilt_data.len() != pointer_size || thunk_value(ilt_data, pointer_size)? != thunk {
            return Err(invalid_long("import lookup and address tables disagree"));
        }
    }

    let ordinal = ordinal_from_thunk(thunk, pointer_size)?;
    if ordinal.is_none() && idata6.is_none() {
        // A zero IAT/ILT pair with no hint/name entry is the null thunk that
        // terminates a DLL's import tables, not an import by ordinal zero.
        if thunk == 0 {
            return Ok(LongMember::Structure);
        }
        return Err(invalid_long("named import has no hint/name entry"));
    }

    let export = match ordinal {
        Some(ordinal) => ImportSymbol::Ordinal(ordinal),
        None => hint_name(section_data(
            idata6.expect("named imports have a hint/name section"),
        )?)?,
    };
    let kind = long_import_kind(&file, iat)?;
    let dll = dll_for_import(&file, &sections, member_name, descriptors)?;
    Ok(LongMember::Import(LibImport { dll, export, kind }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MACHINE_AMD64;

    /// `Sig1`, which must be `IMAGE_FILE_MACHINE_UNKNOWN` (not a machine).
    const SIG1: u16 = 0;
    /// `Sig2` of a short-format import object (`IMPORT_OBJECT_HDR_SIG2`).
    const SIG2: u16 = 0xFFFF;

    /// `Type` field of the header, a 2-bit value at bit 0.
    mod import_type {
        pub const CODE: u16 = 0;
        pub const DATA: u16 = 1;
        pub const CONST: u16 = 2;
    }

    /// `NameType` field of the header, a 3-bit value at bit 2.
    mod name_type {
        pub const ORDINAL: u16 = 0;
        pub const NAME: u16 = 1;
        pub const NAME_NO_PREFIX: u16 = 2;
        pub const NAME_UNDECORATE: u16 = 3;
        pub const NAME_EXPORTAS: u16 = 4;
    }

    /// One short-format import object: the 20-byte header followed by the
    /// NUL-terminated symbol, DLL and (for `NAME_EXPORTAS`) export names.
    fn import_object(
        import_type: u16,
        name_type: u16,
        ordinal_or_hint: u16,
        symbol: &str,
        dll: &str,
        export_as: Option<&str>,
    ) -> Vec<u8> {
        let mut strings = Vec::new();
        for s in [Some(symbol), Some(dll), export_as].into_iter().flatten() {
            strings.extend_from_slice(s.as_bytes());
            strings.push(0);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&SIG1.to_le_bytes());
        out.extend_from_slice(&SIG2.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // Version
        out.extend_from_slice(&MACHINE_AMD64.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        out.extend_from_slice(&ordinal_or_hint.to_le_bytes());
        out.extend_from_slice(&(import_type | name_type << 2).to_le_bytes());
        out.extend_from_slice(&strings);
        out
    }

    /// One archive member: the 60-byte header, the data, and the pad byte the
    /// format adds so the next header starts even.
    fn archive_member(name: &str, data: &[u8]) -> Vec<u8> {
        assert!(name.len() <= 16, "an archive member name is 16 bytes");
        let mut out = vec![b' '; 60];
        out[..name.len()].copy_from_slice(name.as_bytes());
        let size = data.len().to_string();
        out[48..48 + size.len()].copy_from_slice(size.as_bytes());
        out[58] = b'`';
        out[59] = b'\n';
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(b'\n');
        }
        out
    }

    fn archive(members: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
        let mut out = b"!<arch>\n".to_vec();
        for (name, data) in members {
            out.extend_from_slice(&archive_member(name, &data));
        }
        out
    }

    const IMAGE_SCN_CNT_CODE: u32 = 0x0000_0020;
    const IMAGE_SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
    const IMAGE_SCN_LNK_COMDAT: u32 = 0x0000_1000;
    const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
    const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
    const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;
    const IMAGE_SYM_CLASS_EXTERNAL: u8 = 2;
    const IMAGE_SYM_CLASS_SECTION: u8 = 103;
    const IMAGE_REL_AMD64_ADDR32NB: u16 = 0x0003;
    const IMAGE_REL_AMD64_REL32: u16 = 0x0004;

    #[derive(Clone)]
    struct TestRelocation {
        offset: u32,
        symbol: String,
        typ: u16,
    }

    #[derive(Clone)]
    struct TestSection {
        name: String,
        data: Vec<u8>,
        characteristics: u32,
        relocations: Vec<TestRelocation>,
    }

    impl TestSection {
        fn new(name: &str, data: Vec<u8>, characteristics: u32) -> Self {
            Self {
                name: name.into(),
                data,
                characteristics,
                relocations: Vec::new(),
            }
        }

        fn relocation(mut self, offset: u32, symbol: &str, typ: u16) -> Self {
            self.relocations.push(TestRelocation {
                offset,
                symbol: symbol.into(),
                typ,
            });
            self
        }
    }

    #[derive(Clone)]
    struct TestSymbol {
        name: String,
        value: u32,
        section: i16,
        typ: u16,
        storage_class: u8,
        auxiliary: Option<Vec<u8>>,
    }

    fn section_symbol(sections: &[TestSection], name: &str) -> TestSymbol {
        let index = sections
            .iter()
            .position(|section| section.name == name)
            .expect("section symbol names an existing section");
        let section = &sections[index];
        // IMAGE_AUX_SYMBOL_TYPE_SECTION_DEFINITION: length, relocation and
        // line counts, checksum, section number, COMDAT selection, reserved.
        let mut auxiliary = vec![0; 18];
        auxiliary[0..4].copy_from_slice(&(section.data.len() as u32).to_le_bytes());
        auxiliary[4..6].copy_from_slice(&(section.relocations.len() as u16).to_le_bytes());
        auxiliary[12..14].copy_from_slice(&((index + 1) as u16).to_le_bytes());
        auxiliary[14] = 1; // IMAGE_COMDAT_SELECT_NODUPLICATES
        TestSymbol {
            name: section.name.clone(),
            value: 0,
            section: (index + 1) as i16,
            typ: 0,
            storage_class: IMAGE_SYM_CLASS_SECTION,
            auxiliary: Some(auxiliary),
        }
    }

    fn defined_symbol(name: &str, section: i16, typ: u16) -> TestSymbol {
        TestSymbol {
            name: name.into(),
            value: 0,
            section,
            typ,
            storage_class: IMAGE_SYM_CLASS_EXTERNAL,
            auxiliary: None,
        }
    }

    fn undefined_symbol(name: &str) -> TestSymbol {
        defined_symbol(name, 0, 0)
    }

    fn push_coff_name(name: &str, strings: &mut Vec<u8>) -> [u8; 8] {
        if name.len() <= 8 {
            let mut encoded = [0; 8];
            encoded[..name.len()].copy_from_slice(name.as_bytes());
            encoded
        } else {
            let offset = 4 + strings.len() as u32;
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
            let mut encoded = [0; 8];
            encoded[4..8].copy_from_slice(&offset.to_le_bytes());
            encoded
        }
    }

    /// Build a real AMD64 COFF object, including relocations, auxiliary
    /// section symbols and the string table. All bytes are synthetic.
    fn coff_object(sections: Vec<TestSection>, symbols: Vec<TestSymbol>) -> Vec<u8> {
        assert!(sections.len() <= u16::MAX as usize);
        let mut strings = Vec::new();
        let section_names: Vec<_> = sections
            .iter()
            .map(|section| {
                assert!(section.name.len() <= 8, "test section names fit inline");
                push_coff_name(&section.name, &mut strings)
            })
            .collect();
        let symbol_names: Vec<_> = symbols
            .iter()
            .map(|symbol| push_coff_name(&symbol.name, &mut strings))
            .collect();

        let mut symbol_indices = std::collections::HashMap::new();
        let mut symbol_count = 0_u32;
        for symbol in &symbols {
            assert!(
                symbol_indices
                    .insert(symbol.name.as_str(), symbol_count)
                    .is_none(),
                "duplicate synthetic symbol {}",
                symbol.name
            );
            symbol_count += 1 + u32::from(symbol.auxiliary.as_ref().map_or(0, |aux| {
                assert_eq!(aux.len() % 18, 0);
                (aux.len() / 18) as u8
            }));
        }

        let mut cursor = 20 + sections.len() * 40;
        let mut layout = Vec::new();
        for section in &sections {
            let raw = cursor as u32;
            cursor += section.data.len();
            let relocations = cursor as u32;
            cursor += section.relocations.len() * 10;
            layout.push((raw, relocations));
        }
        let symbol_table = cursor as u32;

        let mut out = Vec::new();
        out.extend_from_slice(&MACHINE_AMD64.to_le_bytes());
        out.extend_from_slice(&(sections.len() as u16).to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes()); // TimeDateStamp
        out.extend_from_slice(&symbol_table.to_le_bytes());
        out.extend_from_slice(&symbol_count.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes()); // SizeOfOptionalHeader
        out.extend_from_slice(&0_u16.to_le_bytes()); // Characteristics

        for (index, section) in sections.iter().enumerate() {
            let (raw, relocations) = layout[index];
            out.extend_from_slice(&section_names[index]);
            out.extend_from_slice(&0_u32.to_le_bytes()); // VirtualSize
            out.extend_from_slice(&0_u32.to_le_bytes()); // VirtualAddress
            out.extend_from_slice(&(section.data.len() as u32).to_le_bytes());
            out.extend_from_slice(&raw.to_le_bytes());
            out.extend_from_slice(&relocations.to_le_bytes());
            out.extend_from_slice(&0_u32.to_le_bytes()); // PointerToLinenumbers
            out.extend_from_slice(&(section.relocations.len() as u16).to_le_bytes());
            out.extend_from_slice(&0_u16.to_le_bytes()); // NumberOfLinenumbers
            out.extend_from_slice(&section.characteristics.to_le_bytes());
        }

        for (index, section) in sections.iter().enumerate() {
            out.extend_from_slice(&section.data);
            for relocation in &section.relocations {
                let symbol = symbol_indices[relocation.symbol.as_str()];
                out.extend_from_slice(&relocation.offset.to_le_bytes());
                out.extend_from_slice(&symbol.to_le_bytes());
                out.extend_from_slice(&relocation.typ.to_le_bytes());
            }
            debug_assert_eq!(
                out.len(),
                layout[index].1 as usize + section.relocations.len() * 10,
                "section {index} {} raw={} relocations={}",
                section.name,
                layout[index].0,
                layout[index].1
            );
        }

        for (index, symbol) in symbols.iter().enumerate() {
            out.extend_from_slice(&symbol_names[index]);
            out.extend_from_slice(&symbol.value.to_le_bytes());
            out.extend_from_slice(&symbol.section.to_le_bytes());
            out.extend_from_slice(&symbol.typ.to_le_bytes());
            out.push(symbol.storage_class);
            out.push(
                symbol
                    .auxiliary
                    .as_ref()
                    .map_or(0, |aux| (aux.len() / 18) as u8),
            );
            if let Some(auxiliary) = &symbol.auxiliary {
                out.extend_from_slice(auxiliary);
            }
        }
        out.extend_from_slice(&((4 + strings.len()) as u32).to_le_bytes());
        out.extend_from_slice(&strings);
        out
    }

    fn idata_flags() -> u32 {
        IMAGE_SCN_CNT_INITIALIZED_DATA
            | IMAGE_SCN_LNK_COMDAT
            | IMAGE_SCN_MEM_READ
            | IMAGE_SCN_MEM_WRITE
    }

    fn text_flags() -> u32 {
        IMAGE_SCN_CNT_CODE | IMAGE_SCN_LNK_COMDAT | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_EXECUTE
    }

    fn fixed_import_members(dll: &str) -> Vec<(&'static str, Vec<u8>)> {
        let stem = dll.strip_suffix(".dll").unwrap_or(dll);
        let descriptor = format!("__IMPORT_DESCRIPTOR_{stem}");
        let null_thunk = format!("\x7f{stem}_NULL_THUNK_DATA");
        let null_descriptor = "__NULL_IMPORT_DESCRIPTOR";

        let descriptor_sections = vec![
            TestSection::new(".idata$2", vec![0; 20], idata_flags())
                .relocation(
                    0,
                    &format!("{descriptor}_NULL_THUNK_DATA"),
                    IMAGE_REL_AMD64_ADDR32NB,
                )
                .relocation(12, ".idata$6", IMAGE_REL_AMD64_ADDR32NB)
                .relocation(16, &null_thunk, IMAGE_REL_AMD64_ADDR32NB),
            TestSection::new(".idata$6", [dll.as_bytes(), &[0]].concat(), idata_flags()),
        ];
        let descriptor_symbols = vec![
            section_symbol(&descriptor_sections, ".idata$2"),
            section_symbol(&descriptor_sections, ".idata$6"),
            defined_symbol(&descriptor, 1, 0),
            undefined_symbol(&format!("{descriptor}_NULL_THUNK_DATA")),
            undefined_symbol(&null_thunk),
        ];

        let null_descriptor_sections =
            vec![TestSection::new(".idata$3", vec![0; 20], idata_flags())];
        let null_descriptor_symbols = vec![
            section_symbol(&null_descriptor_sections, ".idata$3"),
            defined_symbol(null_descriptor, 1, 0),
        ];

        let null_thunk_sections = vec![
            TestSection::new(".idata$5", vec![0; 8], idata_flags()),
            TestSection::new(".idata$4", vec![0; 8], idata_flags()),
        ];
        let null_thunk_symbols = vec![
            section_symbol(&null_thunk_sections, ".idata$5"),
            section_symbol(&null_thunk_sections, ".idata$4"),
            defined_symbol(&null_thunk, 1, 0),
        ];

        vec![
            (
                "descriptor.lib/",
                coff_object(descriptor_sections, descriptor_symbols),
            ),
            (
                "null-desc.lib/",
                coff_object(null_descriptor_sections, null_descriptor_symbols),
            ),
            (
                "null-thunk.lib/",
                coff_object(null_thunk_sections, null_thunk_symbols),
            ),
        ]
    }

    #[derive(Clone, Copy)]
    enum LongName<'a> {
        Name { hint: u16, export: &'a str },
        Ordinal(u16),
    }

    fn long_import_object(
        symbol: &str,
        kind: LibImportKind,
        name: LongName<'_>,
        descriptor: &str,
    ) -> Vec<u8> {
        let mut sections = Vec::new();
        if kind == LibImportKind::Code {
            sections.push(
                TestSection::new(".text", vec![0xFF, 0x25, 0, 0, 0, 0], text_flags()).relocation(
                    2,
                    &format!("__imp_{symbol}"),
                    IMAGE_REL_AMD64_REL32,
                ),
            );
        }
        let thunk = match name {
            LongName::Ordinal(ordinal) => (1_u64 << 63) | u64::from(ordinal),
            LongName::Name { .. } => 0,
        };
        let iat = TestSection::new(".idata$5", thunk.to_le_bytes().to_vec(), idata_flags());
        let mut ilt = TestSection::new(".idata$4", thunk.to_le_bytes().to_vec(), idata_flags());
        if let LongName::Name { hint, export } = name {
            ilt = ilt.relocation(0, ".idata$6", IMAGE_REL_AMD64_ADDR32NB);
            sections.push(TestSection::new(
                ".idata$6",
                [&hint.to_le_bytes()[..], export.as_bytes(), &[0]].concat(),
                idata_flags(),
            ));
        }
        sections.push(iat);
        sections.push(ilt);

        let mut symbols = Vec::new();
        for section in &sections {
            symbols.push(section_symbol(&sections, &section.name));
        }
        let iat_section = sections
            .iter()
            .position(|section| section.name == ".idata$5")
            .expect("IAT section") as i16
            + 1;
        if kind != LibImportKind::Data {
            let section = if kind == LibImportKind::Code {
                sections
                    .iter()
                    .position(|section| section.name == ".text")
                    .expect("code section") as i16
                    + 1
            } else {
                iat_section
            };
            symbols.push(defined_symbol(symbol, section, 0x20));
        }
        symbols.push(defined_symbol(&format!("__imp_{symbol}"), iat_section, 0));
        symbols.push(undefined_symbol(descriptor));
        coff_object(sections, symbols)
    }

    fn regular_object() -> Vec<u8> {
        let sections = vec![TestSection::new(".text", vec![0xC3], text_flags())];
        let symbols = vec![
            section_symbol(&sections, ".text"),
            defined_symbol("RegularFunction", 1, 0x20),
        ];
        coff_object(sections, symbols)
    }

    fn section_range(object: &[u8], name: &[u8]) -> std::ops::Range<usize> {
        assert!(object.len() >= 20);
        let count = u16::from_le_bytes(object[2..4].try_into().unwrap()) as usize;
        let index = (0..count)
            .find(|&index| &object[20 + index * 40..28 + index * 40] == name)
            .expect("section exists");
        let header = 20 + index * 40;
        let size =
            u32::from_le_bytes(object[header + 16..header + 20].try_into().unwrap()) as usize;
        let raw = u32::from_le_bytes(object[header + 20..header + 24].try_into().unwrap()) as usize;
        raw..raw + size
    }

    fn set_section_size(object: &mut [u8], name: &[u8], size: u32) {
        let count = u16::from_le_bytes(object[2..4].try_into().unwrap()) as usize;
        let index = (0..count)
            .find(|&index| &object[20 + index * 40..28 + index * 40] == name)
            .expect("section exists");
        let header = 20 + index * 40 + 16;
        object[header..header + 4].copy_from_slice(&size.to_le_bytes());
    }

    #[test]
    fn parses_named_code_imports() {
        // Deliberately out of order, to show that the result is sorted.
        let lib = archive(vec![
            (
                "version.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME,
                    0,
                    "GetFileVersionInfoSizeW",
                    "version.dll",
                    None,
                ),
            ),
            (
                "kernel32.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME,
                    7,
                    "ExitProcess",
                    "kernel32.dll",
                    None,
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(
            parsed.imports,
            [
                LibImport {
                    dll: "kernel32.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 7,
                        name: "ExitProcess".into()
                    },
                    kind: LibImportKind::Code,
                },
                LibImport {
                    dll: "version.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "GetFileVersionInfoSizeW".into()
                    },
                    kind: LibImportKind::Code,
                },
            ]
        );
    }

    #[test]
    fn parses_imports_by_ordinal() {
        let lib = archive(vec![(
            "d3d12.dll/",
            import_object(
                import_type::CODE,
                name_type::ORDINAL,
                42,
                "Alpha",
                "d3d12.dll",
                None,
            ),
        )]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(parsed.imports.len(), 1);
        assert_eq!(parsed.imports[0].dll, "d3d12.dll");
        assert_eq!(parsed.imports[0].export, ImportSymbol::Ordinal(42));
        assert_eq!(parsed.imports[0].kind, LibImportKind::Code);
    }

    #[test]
    fn maps_the_import_kinds() {
        let lib = archive(vec![
            (
                "a.dll/",
                import_object(
                    import_type::DATA,
                    name_type::NAME,
                    0,
                    "tls_index",
                    "a.dll",
                    None,
                ),
            ),
            (
                "b.dll/",
                import_object(
                    import_type::CONST,
                    name_type::NAME,
                    0,
                    "limit",
                    "b.dll",
                    None,
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        let kinds: Vec<_> = parsed.imports.iter().map(|i| i.kind).collect();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(parsed.imports.len(), 2);
        assert!(kinds.contains(&LibImportKind::Data));
        assert!(kinds.contains(&LibImportKind::Const));
        assert!(!kinds.contains(&LibImportKind::Code));
    }

    #[test]
    fn a_name_exported_under_another_name_uses_the_export() {
        let lib = archive(vec![(
            "a.dll/",
            import_object(
                import_type::CODE,
                name_type::NAME_EXPORTAS,
                0,
                "__imp_local",
                "a.dll",
                Some("Remote"),
            ),
        )]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(
            parsed.imports[0].export,
            ImportSymbol::Name {
                hint: 0,
                name: "Remote".into()
            }
        );
    }

    #[test]
    fn prefixed_and_decorated_symbols_are_cleaned_up() {
        // `NAME_NO_PREFIX` drops a leading `?`, `@` or `_`; `NAME_UNDECORATE`
        // also stops at the first `@`. Both are what a linker writes for C
        // symbols, so the map holds the plain export name.
        let lib = archive(vec![
            (
                "a.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME_NO_PREFIX,
                    0,
                    "_Remap",
                    "a.dll",
                    None,
                ),
            ),
            (
                "b.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME_UNDECORATE,
                    0,
                    "?Thing@@YAHXZ",
                    "b.dll",
                    None,
                ),
            ),
            (
                "c.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME_NO_PREFIX,
                    0,
                    "plain",
                    "c.dll",
                    None,
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        let names: Vec<_> = parsed
            .imports
            .iter()
            .map(|i| i.export.to_string())
            .collect();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(names, ["Remap", "Thing", "plain"]);
    }

    #[test]
    fn the_same_import_twice_is_listed_once() {
        let exit_process = || {
            import_object(
                import_type::CODE,
                name_type::NAME,
                0,
                "ExitProcess",
                "kernel32.dll",
                None,
            )
        };
        let lib = archive(vec![
            ("kernel32.dll/", exit_process()),
            ("kernel32.dll/", exit_process()),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.imports.len(), 1);
        assert_eq!(parsed.other_members, 0);
    }

    #[test]
    fn the_same_symbol_of_a_different_kind_is_kept() {
        // A data import (`__imp_`) and a code import of one name differ.
        let lib = archive(vec![
            (
                "a.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME,
                    0,
                    "table",
                    "a.dll",
                    None,
                ),
            ),
            (
                "a.dll/",
                import_object(
                    import_type::DATA,
                    name_type::NAME,
                    0,
                    "table",
                    "a.dll",
                    None,
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.imports.len(), 2);
        assert_ne!(parsed.imports[0].kind, parsed.imports[1].kind);
    }

    #[test]
    fn sorted_ordinal_and_named_exports_order_by_dll_then_name() {
        let lib = archive(vec![
            (
                "b.dll/",
                import_object(
                    import_type::CODE,
                    name_type::ORDINAL,
                    1,
                    "second",
                    "b.dll",
                    None,
                ),
            ),
            (
                "a.dll/",
                import_object(import_type::CODE, name_type::NAME, 0, "zeta", "a.dll", None),
            ),
            (
                "a.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME,
                    0,
                    "alpha",
                    "a.dll",
                    None,
                ),
            ),
            (
                "a.dll/",
                import_object(
                    import_type::CODE,
                    name_type::ORDINAL,
                    9,
                    "first",
                    "a.dll",
                    None,
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        let pairs: Vec<_> = parsed
            .imports
            .iter()
            .map(|i| (i.dll.as_str(), i.export.clone()))
            .collect();
        assert_eq!(
            pairs,
            [
                (
                    "a.dll",
                    ImportSymbol::Name {
                        hint: 0,
                        name: "alpha".into()
                    }
                ),
                (
                    "a.dll",
                    ImportSymbol::Name {
                        hint: 0,
                        name: "zeta".into()
                    }
                ),
                ("a.dll", ImportSymbol::Ordinal(9)),
                ("b.dll", ImportSymbol::Ordinal(1)),
            ]
        );
    }

    #[test]
    fn an_empty_archive_has_no_imports() {
        let parsed = ImportLibrary::parse(b"!<arch>\n").unwrap();
        assert!(parsed.imports.is_empty());
        assert_eq!(parsed.other_members, 0);
    }

    #[test]
    fn linker_and_names_members_are_skipped_not_counted() {
        // What a COFF archive looks like: two linker members, an optional
        // names table, then the import objects.
        let lib = archive(vec![
            ("/", vec![0; 8]),
            ("/", vec![0; 8]),
            ("//", b"a_long_member_name/\n".to_vec()),
            (
                "kernel32.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME,
                    0,
                    "ExitProcess",
                    "kernel32.dll",
                    None,
                ),
            ),
            (
                "user32.dll/",
                import_object(
                    import_type::CODE,
                    name_type::NAME,
                    0,
                    "MessageBoxW",
                    "user32.dll",
                    None,
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.imports.len(), 2);
        assert_eq!(parsed.other_members, 0);
    }

    #[test]
    fn long_imports_decode_names_kinds_and_fixed_members() {
        let mut members = fixed_import_members("sample.dll");
        members.push(("regular.obj/", regular_object()));
        members.push((
            "named-code.obj/",
            long_import_object(
                "NamedCode",
                LibImportKind::Code,
                LongName::Name {
                    hint: 0x1234,
                    export: "NamedCode",
                },
                "__IMPORT_DESCRIPTOR_sample",
            ),
        ));
        members.push((
            "named-data.obj/",
            long_import_object(
                "NamedData",
                LibImportKind::Data,
                LongName::Name {
                    hint: 7,
                    export: "NamedData",
                },
                "__IMPORT_DESCRIPTOR_sample",
            ),
        ));
        members.push((
            "named-const.obj/",
            long_import_object(
                "ConstantValue",
                LibImportKind::Const,
                LongName::Name {
                    hint: 9,
                    export: "ConstantValue",
                },
                "__IMPORT_DESCRIPTOR_sample",
            ),
        ));
        members.push((
            "short.dll/",
            import_object(import_type::CODE, name_type::NAME, 0, "Kept", "a.dll", None),
        ));

        let lib = archive(members);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(
            parsed.other_members, 1,
            "only the regular COFF object is opaque"
        );
        let mut expected = vec![
            LibImport {
                dll: "sample.dll".into(),
                export: ImportSymbol::Name {
                    hint: 0x1234,
                    name: "NamedCode".into(),
                },
                kind: LibImportKind::Code,
            },
            LibImport {
                dll: "sample.dll".into(),
                export: ImportSymbol::Name {
                    hint: 7,
                    name: "NamedData".into(),
                },
                kind: LibImportKind::Data,
            },
            LibImport {
                dll: "sample.dll".into(),
                export: ImportSymbol::Name {
                    hint: 9,
                    name: "ConstantValue".into(),
                },
                kind: LibImportKind::Const,
            },
            LibImport {
                dll: "a.dll".into(),
                export: ImportSymbol::Name {
                    hint: 0,
                    name: "Kept".into(),
                },
                kind: LibImportKind::Code,
            },
        ];
        expected.sort();
        assert_eq!(parsed.imports, expected);
    }

    #[test]
    fn long_ordinal_imports_decode_all_three_kinds() {
        let mut members = fixed_import_members("ordinals.dll");
        for (symbol, kind, ordinal) in [
            ("OrdinalCode", LibImportKind::Code, 11),
            ("OrdinalData", LibImportKind::Data, 12),
            ("OrdinalConst", LibImportKind::Const, 13),
        ] {
            members.push((
                "ordinal.obj/",
                long_import_object(
                    symbol,
                    kind,
                    LongName::Ordinal(ordinal),
                    "__IMPORT_DESCRIPTOR_ordinals",
                ),
            ));
        }
        let parsed = ImportLibrary::parse(&archive(members)).unwrap();
        assert_eq!(parsed.other_members, 0);
        let mut expected = vec![
            LibImport {
                dll: "ordinals.dll".into(),
                export: ImportSymbol::Ordinal(11),
                kind: LibImportKind::Code,
            },
            LibImport {
                dll: "ordinals.dll".into(),
                export: ImportSymbol::Ordinal(12),
                kind: LibImportKind::Data,
            },
            LibImport {
                dll: "ordinals.dll".into(),
                export: ImportSymbol::Ordinal(13),
                kind: LibImportKind::Const,
            },
        ];
        expected.sort();
        assert_eq!(parsed.imports, expected);
    }

    #[test]
    fn long_imports_resolve_indirect_descriptor_dll_names() {
        // MinGW-style libraries name the archive member after the .lib and
        // define the DLL string in a separate `.idata$7` "iname" object.
        let descriptor_sections = vec![
            TestSection::new(".idata$2", vec![0; 20], idata_flags()).relocation(
                12,
                "__sample_iname",
                IMAGE_REL_AMD64_ADDR32NB,
            ),
        ];
        let descriptor_symbols = vec![
            section_symbol(&descriptor_sections, ".idata$2"),
            defined_symbol("__IMPORT_DESCRIPTOR_sample", 1, 0),
            undefined_symbol("__sample_iname"),
        ];
        let iname_sections = vec![TestSection::new(
            ".idata$7",
            [b"sample.dll".as_slice(), &[0]].concat(),
            idata_flags(),
        )];
        let iname_symbols = vec![
            section_symbol(&iname_sections, ".idata$7"),
            defined_symbol("__sample_iname", 1, 0),
        ];
        let lib = archive(vec![
            (
                "head.obj/",
                coff_object(descriptor_sections, descriptor_symbols),
            ),
            ("iname.obj/", coff_object(iname_sections, iname_symbols)),
            (
                "code.obj/",
                long_import_object(
                    "IndirectCode",
                    LibImportKind::Code,
                    LongName::Name {
                        hint: 3,
                        export: "IndirectCode",
                    },
                    "__IMPORT_DESCRIPTOR_sample",
                ),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(parsed.imports.len(), 1);
        assert_eq!(parsed.imports[0].dll, "sample.dll");
        assert_eq!(parsed.imports[0].kind, LibImportKind::Code);
    }

    #[test]
    fn a_dll_named_archive_member_is_a_fallback() {
        let lib = archive(vec![(
            "direct.dll/",
            long_import_object(
                "DirectCode",
                LibImportKind::Code,
                LongName::Name {
                    hint: 0,
                    export: "DirectCode",
                },
                "__IMPORT_DESCRIPTOR_direct",
            ),
        )]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.other_members, 0);
        assert_eq!(parsed.imports[0].dll, "direct.dll");
    }

    fn malformed_long(object: Vec<u8>) -> PeError {
        let mut members = fixed_import_members("sample.dll");
        members.push(("bad.obj/", object));
        match ImportLibrary::parse(&archive(members)) {
            Err(error) => error,
            Ok(_) => panic!("malformed long import was accepted"),
        }
    }

    fn assert_malformed_long(object: Vec<u8>, message: &str) {
        match malformed_long(object) {
            PeError::Malformed(error) => assert!(
                error.contains(message),
                "expected {message:?} in error, got {error:?}"
            ),
            other => panic!("expected malformed import, got {other:?}"),
        }
    }

    fn named_long_object() -> Vec<u8> {
        long_import_object(
            "NamedCode",
            LibImportKind::Code,
            LongName::Name {
                hint: 0x1234,
                export: "NamedCode",
            },
            "__IMPORT_DESCRIPTOR_sample",
        )
    }

    fn ordinal_long_object(ordinal: u16) -> Vec<u8> {
        long_import_object(
            "OrdinalCode",
            LibImportKind::Code,
            LongName::Ordinal(ordinal),
            "__IMPORT_DESCRIPTOR_sample",
        )
    }

    #[test]
    fn a_truncated_coff_import_object_is_malformed() {
        let mut object = named_long_object();
        object.truncate(80);
        assert_malformed_long(object, "invalid long-format import member");
    }

    #[test]
    fn a_truncated_import_address_entry_is_malformed() {
        let mut object = named_long_object();
        set_section_size(&mut object, b".idata$5", 7);
        assert_malformed_long(object, "wrong size");
    }

    #[test]
    fn a_truncated_hint_or_name_entry_is_malformed() {
        let mut short_hint = named_long_object();
        set_section_size(&mut short_hint, b".idata$6", 1);
        assert_malformed_long(short_hint, "shorter than its hint");

        let mut missing_name = named_long_object();
        set_section_size(&mut missing_name, b".idata$6", 2);
        assert_malformed_long(missing_name, "not NUL-terminated");
    }

    #[test]
    fn an_unterminated_export_name_is_malformed() {
        let mut object = named_long_object();
        let name = section_range(&object, b".idata$6");
        object[name.end - 1] = b'X';
        assert_malformed_long(object, "not NUL-terminated");
    }

    #[test]
    fn invalid_ordinal_thunks_are_malformed() {
        for value in [1_u64 << 63, (1_u64 << 63) | 7 | (1 << 16)] {
            let mut object = ordinal_long_object(7);
            for section in [b".idata$4".as_slice(), b".idata$5".as_slice()] {
                let range = section_range(&object, section);
                object[range].copy_from_slice(&value.to_le_bytes());
            }
            assert_malformed_long(object, "invalid ordinal import thunk");
        }
    }

    #[test]
    fn mismatched_lookup_and_address_thunks_are_malformed() {
        let mut object = ordinal_long_object(7);
        let ilt = section_range(&object, b".idata$4");
        object[ilt].fill(0);
        assert_malformed_long(object, "disagree");
    }

    #[test]
    fn an_import_without_an_address_symbol_is_malformed() {
        let sections = vec![
            TestSection::new(".idata$5", vec![0; 8], idata_flags()),
            TestSection::new(
                ".idata$6",
                [&0_u16.to_le_bytes()[..], b"NoSymbol\0"].concat(),
                idata_flags(),
            ),
        ];
        let symbols = vec![
            section_symbol(&sections, ".idata$5"),
            section_symbol(&sections, ".idata$6"),
        ];
        assert_malformed_long(
            coff_object(sections, symbols),
            "missing import address symbol",
        );
    }

    #[test]
    fn malformed_fixed_descriptor_members_are_not_silently_counted() {
        let descriptor_sections = vec![
            TestSection::new(".idata$2", vec![0; 19], idata_flags()),
            TestSection::new(
                ".idata$6",
                [b"sample.dll".as_slice(), &[0]].concat(),
                idata_flags(),
            ),
        ];
        let descriptor_symbols = vec![
            section_symbol(&descriptor_sections, ".idata$2"),
            section_symbol(&descriptor_sections, ".idata$6"),
            defined_symbol("__IMPORT_DESCRIPTOR_sample", 1, 0),
        ];
        assert_malformed_long(
            coff_object(descriptor_sections, descriptor_symbols),
            "descriptor is not 20 bytes",
        );

        let null_sections = vec![TestSection::new(".idata$3", vec![1; 20], idata_flags())];
        let null_symbols = vec![
            section_symbol(&null_sections, ".idata$3"),
            defined_symbol("__NULL_IMPORT_DESCRIPTOR", 1, 0),
        ];
        assert_malformed_long(
            coff_object(null_sections, null_symbols),
            "null import descriptor is not 20 zero bytes",
        );
    }

    #[test]
    fn a_truncated_short_import_is_malformed_not_an_opaque_member() {
        let mut short = import_object(
            import_type::CODE,
            name_type::NAME,
            0,
            "Cut",
            "cut.dll",
            None,
        );
        short.truncate(24);
        let lib = archive(vec![("short.lib/", short)]);
        assert!(matches!(
            ImportLibrary::parse(&lib),
            Err(PeError::Malformed(message)) if message.contains("short-format import")
        ));
    }

    #[test]
    fn odd_sized_members_are_padded_aligned() {
        // 20-byte header plus 9 bytes of strings: the archive pads one byte,
        // and the next member must still be found.
        let odd = import_object(import_type::CODE, name_type::NAME, 0, "f", "ab", None);
        assert_eq!(odd.len() % 2, 1);
        let lib = archive(vec![
            ("a.dll/", odd),
            (
                "b.dll/",
                import_object(import_type::CODE, name_type::NAME, 0, "Next", "b.dll", None),
            ),
        ]);
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(parsed.imports.len(), 2);
        assert_eq!(parsed.other_members, 0);
    }

    #[test]
    fn names_that_are_not_utf8_are_reported_lossily() {
        // The symbol name "Café" is stored as UTF-8; replacing its lead byte
        // leaves a stray continuation byte, so the member holds a name that
        // is not valid UTF-8.
        let mut lib = archive(vec![(
            "x.dll/",
            import_object(
                import_type::CODE,
                name_type::NAME,
                0,
                "Caf\u{e9}",
                "x.dll",
                None,
            ),
        )]);
        let at = lib
            .windows(2)
            .position(|w| w == [0xC3, 0xA9])
            .expect("the name is in the member");
        lib[at] = 0xFF;
        let parsed = ImportLibrary::parse(&lib).unwrap();
        assert_eq!(
            parsed.imports[0].export,
            // One replacement character for the invalid byte, one for the
            // continuation byte that is then unexpected.
            ImportSymbol::Name {
                hint: 0,
                name: "Caf\u{fffd}\u{fffd}".into()
            }
        );
    }

    #[test]
    fn rejects_input_that_is_not_an_archive() {
        let cases: [&[u8]; 3] = [
            b"",
            b"MZ a PE image, not a library",
            b"!<arch>", // truncated magic
        ];
        for data in cases {
            assert!(
                matches!(ImportLibrary::parse(data), Err(PeError::Malformed(_))),
                "{data:?} must be rejected"
            );
        }
    }

    #[test]
    fn rejects_a_truncated_member_header() {
        let mut data = b"!<arch>\n".to_vec();
        data.extend_from_slice(&[b'x'; 20]);
        assert!(matches!(
            ImportLibrary::parse(&data),
            Err(PeError::Malformed(_))
        ));
    }

    #[test]
    fn rejects_a_member_whose_data_is_cut_off() {
        // The header promises 0x100 bytes, the archive holds 4.
        let mut data = b"!<arch>\n".to_vec();
        let mut member = archive_member("a.dll/", &[0u8; 0x100]);
        member.truncate(60 + 4);
        data.extend_from_slice(&member);
        assert!(matches!(
            ImportLibrary::parse(&data),
            Err(PeError::Malformed(_))
        ));
    }

    #[test]
    fn empty_import_names_are_malformed() {
        let empty_dll = archive(vec![(
            "a.dll/",
            import_object(import_type::CODE, name_type::NAME, 0, "Api", "", None),
        )]);
        assert!(matches!(
            ImportLibrary::parse(&empty_dll),
            Err(PeError::Malformed(message)) if message.contains("empty DLL")
        ));

        let empty_symbol = archive(vec![(
            "a.dll/",
            import_object(import_type::CODE, name_type::NAME, 0, "", "a.dll", None),
        )]);
        assert!(matches!(
            ImportLibrary::parse(&empty_symbol),
            Err(PeError::Malformed(message)) if message.contains("empty export")
        ));
    }

    #[test]
    fn hostile_archive_sizes_are_rejected_without_wrapping() {
        let member = archive_member("a.dll/", &[0u8; 8]);
        let mut data = b"!<arch>\n".to_vec();
        data.extend_from_slice(&member);
        // The first member begins immediately after the eight-byte magic.
        let size_field = 8 + 48;
        data[size_field..size_field + 10].copy_from_slice(b"9999999999");
        assert!(matches!(
            ImportLibrary::parse(&data),
            Err(PeError::Malformed(_))
        ));
    }
}
