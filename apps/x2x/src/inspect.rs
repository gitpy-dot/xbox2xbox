//! Read-only PE inspection and COFF import-library reports.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use x2x_pe::implib::{ImportLibrary, LibImportKind};
use x2x_pe::{
    CodeViewInfo, ExportInfo, ImageInfo, ImportModule, ImportSymbol, SectionInfo, TlsInfo, layout,
};

use crate::line;

/// Reads and renders one PE32+ image without mapping or executing it.
pub fn run(path: &Path, list_imports: bool, list_exports: bool) -> Result<()> {
    let data = read_file(path)?;
    let report = render_image(path, &data, list_imports, list_exports)?;
    print!("{report}");
    Ok(())
}

/// Reads and renders one COFF import library without loading it.
pub fn run_lib_exports(path: &Path, list: bool) -> Result<()> {
    let data = read_file(path)?;
    let report = render_lib(path, &data, list)?;
    print!("{report}");
    Ok(())
}

fn read_file(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

/// Parses `data` and returns the complete human-readable inspection report.
///
/// Import and export lists are summaries unless their respective flag is set.
/// Headers, sections, TLS and CodeView records are always reported, including
/// an explicit `none` when the image has no TLS or CodeView record.
pub fn render_image(
    path: &Path,
    data: &[u8],
    list_imports: bool,
    list_exports: bool,
) -> Result<String> {
    let info = ImageInfo::parse(data).with_context(|| format!("parsing {}", path.display()))?;
    Ok(render_image_info(
        path,
        data.len(),
        &info,
        list_imports,
        list_exports,
    ))
}

/// Parses `data` and returns a per-DLL summary, optionally listing every pair.
pub fn render_lib(path: &Path, data: &[u8], list: bool) -> Result<String> {
    let library =
        ImportLibrary::parse(data).with_context(|| format!("parsing {}", path.display()))?;
    Ok(render_lib_info(path, &library, list))
}

fn render_image_info(
    path: &Path,
    file_size: usize,
    info: &ImageInfo,
    list_imports: bool,
    list_exports: bool,
) -> String {
    let mut out = String::new();
    line!(out, "file           {}", path.display());
    line!(out, "file size      {file_size} bytes");
    line!(out, "machine        AMD64 ({:#06x})", info.machine);
    line!(
        out,
        "timestamp      {} ({:#010x})",
        info.timestamp,
        info.timestamp
    );
    line!(
        out,
        "characteristics {:#06x}{}",
        info.characteristics,
        file_characteristics(info.characteristics)
    );
    line!(
        out,
        "kind           {}",
        if info.is_dll() { "DLL" } else { "EXE" }
    );
    line!(
        out,
        "subsystem      {} ({})",
        info.subsystem,
        info.subsystem_name()
    );
    line!(out, "image base     {:#x}", info.image_base);
    line!(out, "image size     {:#x}", info.size_of_image);
    line!(out, "entry RVA      {:#x}", info.entry_rva);
    line!(
        out,
        "stack          reserve {:#x} commit {:#x}",
        info.stack_reserve,
        info.stack_commit
    );
    line!(
        out,
        "dll flags      {:#06x}{}",
        info.dll_characteristics,
        dll_characteristics(info.dll_characteristics)
    );
    line!(
        out,
        "relocations    {}   exception table {}   load config {}",
        yes(info.has_relocations),
        yes(info.has_exception_table),
        yes(info.has_load_config)
    );

    line!(out, "\nsections      {}", info.sections.len());
    render_sections(&mut out, &info.sections);

    line!(
        out,
        "\nimports        {} functions from {} DLLs",
        info.import_count(),
        info.imports.len()
    );
    render_imports(&mut out, &info.imports, list_imports);
    let delay_count: usize = info.delay_imports.iter().map(|m| m.entries.len()).sum();
    line!(
        out,
        "\ndelay imports  {delay_count} functions from {} DLLs",
        info.delay_imports.len()
    );
    render_imports(&mut out, &info.delay_imports, list_imports);

    line!(out, "\nexports        {}", info.exports.len());
    if list_exports {
        render_exports(&mut out, &info.exports);
    }

    line!(out, "\nTLS");
    render_tls(&mut out, info.tls.as_ref());
    line!(out, "\nCodeView");
    render_codeview(&mut out, info.codeview.as_ref());
    out
}

fn render_sections(out: &mut String, sections: &[SectionInfo]) {
    if sections.is_empty() {
        line!(out, "  (none)");
        return;
    }
    for section in sections {
        line!(
            out,
            "  {:<8} rva {:#010x} vsize {:#010x} file {:#010x} raw {:#010x} flags {:#010x}",
            section.name.trim_end_matches('\0'),
            section.rva,
            section.virtual_size,
            section.file_offset,
            section.file_size,
            section.characteristics
        );
    }
}

fn render_imports(out: &mut String, modules: &[ImportModule], list: bool) {
    if modules.is_empty() {
        line!(out, "  (none)");
        return;
    }
    for module in modules {
        line!(out, "  {:<48} {:>5}", module.dll, module.entries.len());
        if !list {
            continue;
        }
        for entry in &module.entries {
            match &entry.symbol {
                ImportSymbol::Name { hint, name } => line!(
                    out,
                    "      name {name} (hint {hint}, IAT RVA {:#x})",
                    entry.iat_slot_rva
                ),
                ImportSymbol::Ordinal(ordinal) => line!(
                    out,
                    "      ordinal #{ordinal} (IAT RVA {:#x})",
                    entry.iat_slot_rva
                ),
            }
        }
    }
}

fn render_exports(out: &mut String, exports: &[ExportInfo]) {
    if exports.is_empty() {
        line!(out, "  (none)");
        return;
    }
    for export in exports {
        let name = export.name.as_deref().unwrap_or("(by ordinal)");
        match (&export.rva, &export.forward) {
            (_, Some(forward)) => {
                line!(out, "  {:>5}  {name} -> {forward}", export.ordinal);
            }
            (Some(rva), _) => line!(out, "  {:>5}  {name}  RVA {rva:#x}", export.ordinal),
            _ => line!(out, "  {:>5}  {name}", export.ordinal),
        }
    }
}

fn render_tls(out: &mut String, tls: Option<&TlsInfo>) {
    let Some(tls) = tls else {
        line!(out, "  none");
        return;
    };
    line!(out, "  directory RVA {:#x}", tls.directory_rva);
    line!(out, "  callbacks VA  {:#x}", tls.callbacks_va);
    line!(out, "  callbacks     {}", tls.callback_rvas.len());
    for (index, rva) in tls.callback_rvas.iter().enumerate() {
        line!(out, "    [{index}] RVA {rva:#x}");
    }
}

fn render_codeview(out: &mut String, codeview: Option<&CodeViewInfo>) {
    let Some(codeview) = codeview else {
        line!(out, "  none");
        return;
    };
    line!(out, "  pdb           {}", codeview.pdb_path);
    line!(out, "  guid          {}", guid_string(&codeview.guid));
    line!(out, "  age           {}", codeview.age);
    line!(out, "  symbol key    {}", codeview.symbol_key());
}

fn guid_string(guid: &[u8; 16]) -> String {
    let d1 = u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]);
    let d2 = u16::from_le_bytes([guid[4], guid[5]]);
    let d3 = u16::from_le_bytes([guid[6], guid[7]]);
    format!(
        "{d1:08X}-{d2:04X}-{d3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        guid[8], guid[9], guid[10], guid[11], guid[12], guid[13], guid[14], guid[15]
    )
}

fn render_lib_info(path: &Path, library: &ImportLibrary, list: bool) -> String {
    let mut by_dll: BTreeMap<String, Vec<&x2x_pe::implib::LibImport>> = BTreeMap::new();
    for import in &library.imports {
        by_dll
            .entry(import.dll.to_ascii_lowercase())
            .or_default()
            .push(import);
    }

    let mut out = String::new();
    line!(out, "file           {}", path.display());
    line!(
        out,
        "{} exports from {} DLLs ({} other members)",
        library.imports.len(),
        by_dll.len(),
        library.other_members
    );
    for (dll, imports) in &mut by_dll {
        imports.sort_by(|a, b| a.export.cmp(&b.export).then_with(|| a.kind.cmp(&b.kind)));
        line!(out, "\n{dll:<48} {:>5}", imports.len());
        if list {
            for import in imports.iter() {
                line!(
                    out,
                    "    {dll}!{}  [{}]",
                    display_symbol(&import.export),
                    kind_name(import.kind)
                );
            }
        }
    }
    out
}

fn display_symbol(symbol: &ImportSymbol) -> String {
    match symbol {
        ImportSymbol::Name { name, .. } if name.starts_with('#') => format!("#{name}"),
        ImportSymbol::Name { name, .. } => name.clone(),
        ImportSymbol::Ordinal(ordinal) => format!("#{ordinal}"),
    }
}

fn kind_name(kind: LibImportKind) -> &'static str {
    match kind {
        LibImportKind::Code => "code",
        LibImportKind::Data => "data",
        LibImportKind::Const => "const",
    }
}

fn yes(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn file_characteristics(value: u16) -> String {
    let names = [
        (0x0001, "relocs-stripped"),
        (0x0002, "executable"),
        (0x0020, "large-address-aware"),
        (layout::file_flags::DLL, "dll"),
    ];
    flag_names(value, &names)
}

fn dll_characteristics(value: u16) -> String {
    use layout::dll_flags::*;
    let names = [
        (HIGH_ENTROPY_VA, "high-entropy-va"),
        (DYNAMIC_BASE, "dynamic-base"),
        (FORCE_INTEGRITY, "force-integrity"),
        (NX_COMPAT, "nx"),
        (APPCONTAINER, "appcontainer"),
        (GUARD_CF, "cfg"),
    ];
    flag_names(value, &names)
}

fn flag_names(value: u16, names: &[(u16, &str)]) -> String {
    let set: Vec<_> = names
        .iter()
        .filter(|(flag, _)| value & flag != 0)
        .map(|(_, name)| *name)
        .collect();
    if set.is_empty() {
        String::new()
    } else {
        format!("  ({})", set.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x2x_pe::implib::LibImport;
    use x2x_pe::{ImportEntry, MACHINE_AMD64};

    fn image() -> ImageInfo {
        ImageInfo {
            machine: MACHINE_AMD64,
            characteristics: layout::file_flags::DLL | 0x0022,
            timestamp: 0x1234_5678,
            subsystem: layout::subsystem::XBOX,
            dll_characteristics: layout::dll_flags::HIGH_ENTROPY_VA
                | layout::dll_flags::DYNAMIC_BASE
                | layout::dll_flags::NX_COMPAT,
            image_base: 0x1_8000_0000,
            size_of_image: 0x2000,
            entry_rva: 0x1000,
            stack_reserve: 0x100_0000,
            stack_commit: 0x1000,
            sections: vec![SectionInfo {
                name: ".text\0\0\0".into(),
                rva: 0x1000,
                virtual_size: 0x800,
                file_offset: 0x200,
                file_size: 0x600,
                characteristics: 0x6000_0020,
            }],
            imports: vec![ImportModule {
                dll: "Synthetic.dll".into(),
                entries: vec![
                    ImportEntry {
                        symbol: ImportSymbol::Name {
                            hint: 7,
                            name: "NamedImport".into(),
                        },
                        iat_slot_rva: 0x1800,
                    },
                    ImportEntry {
                        symbol: ImportSymbol::Ordinal(42),
                        iat_slot_rva: 0x1808,
                    },
                ],
            }],
            delay_imports: vec![ImportModule {
                dll: "Delay.dll".into(),
                entries: vec![ImportEntry {
                    symbol: ImportSymbol::Name {
                        hint: 0,
                        name: "DelayedImport".into(),
                    },
                    iat_slot_rva: 0x1810,
                }],
            }],
            exports: vec![
                ExportInfo {
                    name: Some("NamedExport".into()),
                    ordinal: 1,
                    rva: Some(0x1000),
                    forward: None,
                },
                ExportInfo {
                    name: Some("Forwarded".into()),
                    ordinal: 2,
                    rva: None,
                    forward: Some("other.dll.Target".into()),
                },
            ],
            tls: Some(TlsInfo {
                directory_rva: 0x1900,
                callbacks_va: 0x1_8000_1940,
                callback_rvas: vec![0x1000, 0x1010],
            }),
            has_relocations: true,
            has_exception_table: true,
            has_load_config: false,
            codeview: Some(CodeViewInfo {
                pdb_path: "synthetic.pdb".into(),
                guid: [
                    0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x10, 0x32, 0x54, 0x76, 0x98,
                    0xBA, 0xDC, 0xFE,
                ],
                age: 9,
            }),
        }
    }

    #[test]
    fn image_report_contains_all_headers_sections_tls_and_codeview() {
        let info = image();
        let report = render_image_info(Path::new("synthetic.dll"), 1234, &info, true, true);
        for expected in [
            "file size      1234 bytes",
            "machine        AMD64 (0x8664)",
            "timestamp      305419896 (0x12345678)",
            "characteristics 0x2022  (executable, large-address-aware, dll)",
            "kind           DLL",
            "subsystem      14 (xbox)",
            "image base     0x180000000",
            "image size     0x2000",
            "entry RVA      0x1000",
            "stack          reserve 0x1000000 commit 0x1000",
            "dll flags      0x0160  (high-entropy-va, dynamic-base, nx)",
            "relocations    yes   exception table yes   load config no",
            ".text",
            "file 0x00000200",
            "NamedImport (hint 7, IAT RVA 0x1800)",
            "ordinal #42 (IAT RVA 0x1808)",
            "DelayedImport",
            "NamedExport  RVA 0x1000",
            "Forwarded -> other.dll.Target",
            "directory RVA 0x1900",
            "callbacks VA  0x180001940",
            "[1] RVA 0x1010",
            "pdb           synthetic.pdb",
            "guid          67452301-AB89-EFCD-1032-547698BADCFE",
            "age           9",
            "symbol key    67452301AB89EFCD1032547698BADCFE9",
        ] {
            assert!(
                report.contains(expected),
                "missing {expected:?} in:\n{report}"
            );
        }
    }

    #[test]
    fn absent_tls_and_codeview_are_reported_explicitly() {
        let mut info = image();
        info.tls = None;
        info.codeview = None;
        let report = render_image_info(Path::new("synthetic.exe"), 0, &info, false, false);
        assert!(report.contains("\nTLS\n  none\n"));
        assert!(report.contains("\nCodeView\n  none\n"));
        assert!(!report.contains("NamedImport"));
        assert!(!report.contains("NamedExport"));
        assert!(report.contains("imports        2 functions from 1 DLLs"));
        assert!(report.contains("delay imports  1 functions from 1 DLLs"));
        assert!(report.contains("exports        2"));
    }

    #[test]
    fn import_library_report_groups_counts_and_lists_kinds() {
        let library = ImportLibrary {
            imports: vec![
                LibImport {
                    dll: "SYNTHETIC.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "Named".into(),
                    },
                    kind: LibImportKind::Code,
                },
                LibImport {
                    dll: "synthetic.dll".into(),
                    export: ImportSymbol::Ordinal(42),
                    kind: LibImportKind::Data,
                },
                LibImport {
                    dll: "synthetic.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "Named".into(),
                    },
                    kind: LibImportKind::Data,
                },
                LibImport {
                    dll: "other.dll".into(),
                    export: ImportSymbol::Name {
                        hint: 0,
                        name: "#literal".into(),
                    },
                    kind: LibImportKind::Const,
                },
            ],
            other_members: 3,
        };
        let summary = render_lib_info(Path::new("synthetic.lib"), &library, false);
        assert!(summary.contains("4 exports from 2 DLLs (3 other members)"));
        assert!(!summary.contains("synthetic.dll!Named"));

        let list = render_lib_info(Path::new("synthetic.lib"), &library, true);
        assert!(list.contains("synthetic.dll!Named  [code]"));
        assert!(list.contains("synthetic.dll!Named  [data]"));
        assert!(list.contains("synthetic.dll!#42  [data]"));
        assert!(list.contains("other.dll!##literal  [const]"));
    }
}
