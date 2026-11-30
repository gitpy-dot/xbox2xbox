//! Symbol-level census of PE imports and COFF import-library declarations.
//!
//! Classification queries the same HLE registry and host policy used by the
//! loader. Strict mode still reports host pass-through as missing coverage.
//! Scanning is read-only and deterministic.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use x2x_core::Config;
use x2x_pe::implib::ImportLibrary;
use x2x_pe::{ImageInfo, ImportSymbol};

use crate::line;

/// Scans the given roots and prints the aggregate report.
pub fn run(paths: Vec<PathBuf>, strict: bool, list_missing: bool) -> Result<()> {
    let paths = default_paths(paths)?;
    let census = scan(&paths, strict)?;
    print!("{}", render(&census, strict, list_missing));
    Ok(())
}

/// Uses explicit paths, or the configured game and test-title directories.
pub fn default_paths(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !paths.is_empty() {
        return Ok(paths);
    }
    let config = Config::load()?;
    let all = configured_paths(&config);
    anyhow::ensure!(
        !all.is_empty(),
        "no paths given and none configured (see x2x.example.toml)"
    );
    Ok(all)
}

fn configured_paths(config: &Config) -> Vec<PathBuf> {
    config
        .game_dir
        .iter()
        .chain(&config.test_titles)
        .cloned()
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum FunctionKey {
    Name(String),
    Ordinal(u16),
}

impl From<&ImportSymbol> for FunctionKey {
    fn from(symbol: &ImportSymbol) -> Self {
        match symbol {
            ImportSymbol::Name { name, .. } => Self::Name(name.clone()),
            ImportSymbol::Ordinal(ordinal) => Self::Ordinal(*ordinal),
        }
    }
}

impl fmt::Display for FunctionKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // A literal leading '#' must not be confused with an ordinal.
            Self::Name(name) if name.starts_with('#') => write!(formatter, "#{name}"),
            Self::Name(name) => formatter.write_str(name),
            Self::Ordinal(ordinal) => write!(formatter, "#{ordinal}"),
        }
    }
}

/// Loader-equivalent classification of one import.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Classification {
    Hle,
    Host,
    Unknown,
}

fn hle_symbol(symbol: &ImportSymbol) -> x2x_hle::ImportSymbol {
    match symbol {
        ImportSymbol::Name { hint, name } => x2x_hle::ImportSymbol::Name {
            hint: *hint,
            name: name.clone(),
        },
        ImportSymbol::Ordinal(ordinal) => x2x_hle::ImportSymbol::Ordinal(*ordinal),
    }
}

fn classify(dll: &str, symbol: &ImportSymbol) -> Classification {
    static RUNTIME: std::sync::LazyLock<x2x_hle::HleResolver> =
        std::sync::LazyLock::new(|| x2x_hle::HleResolver::new(x2x_hle::HostPolicy::none()));
    static HOST: std::sync::LazyLock<x2x_hle::HleResolver> =
        std::sync::LazyLock::new(x2x_hle::HleResolver::default);
    let symbol = hle_symbol(symbol);
    match RUNTIME.classify(dll, &symbol) {
        Some(x2x_hle::Provenance::Hle) => Classification::Hle,
        Some(x2x_hle::Provenance::Title) => Classification::Unknown,
        Some(x2x_hle::Provenance::Host) | None => match HOST.classify(dll, &symbol) {
            Some(x2x_hle::Provenance::Host) => Classification::Host,
            Some(x2x_hle::Provenance::Hle) => Classification::Hle,
            Some(x2x_hle::Provenance::Title) | None => Classification::Unknown,
        },
    }
}

#[derive(Default)]
struct DllStats {
    functions: BTreeSet<FunctionKey>,
    hle: usize,
    host: usize,
    unknown: usize,
    missing: usize,
    images: BTreeSet<PathBuf>,
    libraries: BTreeSet<PathBuf>,
}

type MissingImports = BTreeMap<(String, FunctionKey), BTreeSet<PathBuf>>;

#[derive(Default)]
struct Census {
    strict: bool,
    images: usize,
    libraries: usize,
    errors: Vec<String>,
    dlls: BTreeMap<String, DllStats>,
    missing: MissingImports,
}

/// Recursively scans PE images and COFF archives under `roots`.
///
/// A missing or unreadable explicit root is fatal. Errors below a readable
/// root, and malformed candidate files, are collected and reported while the
/// remaining files are still scanned. Symlinked directories are not followed.
fn scan(roots: &[PathBuf], strict: bool) -> Result<Census> {
    let mut census = Census {
        strict,
        ..Census::default()
    };
    let mut seen = BTreeSet::new();

    for root in roots {
        let metadata = fs::metadata(root)
            .with_context(|| format!("cannot scan census input {}", root.display()))?;
        if metadata.is_dir() {
            walk_root(root, &mut seen, &mut census)?;
        } else if metadata.is_file() {
            scan_file(root, &mut seen, &mut census);
        } else {
            anyhow::bail!("census input {} is not a file or directory", root.display());
        }
    }

    Ok(census)
}

fn walk_root(root: &Path, seen: &mut BTreeSet<PathBuf>, census: &mut Census) -> Result<()> {
    let mut pending = vec![(root.to_path_buf(), true)];
    while let Some((directory, is_root)) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if is_root => {
                return Err(error)
                    .with_context(|| format!("cannot scan census input {}", root.display()));
            }
            Err(error) => {
                census
                    .errors
                    .push(format!("{}: {error}", directory.display()));
                continue;
            }
        };

        let mut children = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => children.push(entry),
                Err(error) => census
                    .errors
                    .push(format!("{}: {error}", directory.display())),
            }
        }
        children.sort_by_key(|entry| entry.file_name());
        for entry in children.into_iter().rev() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push((path, false)),
                Ok(kind) if kind.is_file() => scan_file(&path, seen, census),
                Ok(_) => {}
                Err(error) => census.errors.push(format!("{}: {error}", path.display())),
            }
        }
    }
    Ok(())
}

fn scan_file(path: &Path, seen: &mut BTreeSet<PathBuf>, census: &mut Census) {
    let identity = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(identity) {
        return;
    }

    let prefix = match read_prefix(path) {
        Ok(prefix) => prefix,
        Err(error) => {
            census.errors.push(format!("{}: {error}", path.display()));
            return;
        }
    };
    if prefix.starts_with(b"MZ") {
        match fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|data| {
                ImageInfo::parse(&data).with_context(|| format!("parsing {}", path.display()))
            }) {
            Ok(info) => {
                tally_image(path, &info, census);
            }
            Err(error) => census.errors.push(format!("{}: {error}", path.display())),
        }
    } else if prefix.starts_with(b"!<arch>\n") {
        match fs::read(path)
            .map_err(anyhow::Error::from)
            .and_then(|data| {
                ImportLibrary::parse(&data).with_context(|| format!("parsing {}", path.display()))
            }) {
            Ok(library) => {
                tally_library(path, &library, census);
            }
            Err(error) => census.errors.push(format!("{}: {error}", path.display())),
        }
    }
}

fn read_prefix(path: &Path) -> std::io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let mut prefix = Vec::with_capacity(8);
    file.take(8).read_to_end(&mut prefix)?;
    Ok(prefix)
}

fn tally_image(path: &Path, info: &ImageInfo, census: &mut Census) {
    census.images += 1;
    for module in info.imports.iter().chain(&info.delay_imports) {
        tally_module(path, &module.dll, &module.entries, census);
    }
}

fn tally_library(path: &Path, library: &ImportLibrary, census: &mut Census) {
    census.libraries += 1;
    for import in &library.imports {
        tally_symbol(
            path,
            &import.dll,
            &import.export,
            SourceKind::Library,
            census,
        );
    }
}

#[derive(Clone, Copy)]
enum SourceKind {
    Image,
    Library,
}

fn tally_module(path: &Path, dll: &str, entries: &[x2x_pe::ImportEntry], census: &mut Census) {
    for entry in entries {
        tally_symbol(path, dll, &entry.symbol, SourceKind::Image, census);
    }
}

fn tally_symbol(
    path: &Path,
    dll: &str,
    symbol: &ImportSymbol,
    source: SourceKind,
    census: &mut Census,
) {
    let dll = dll.to_ascii_lowercase();
    let function = FunctionKey::from(symbol);
    let stats = census.dlls.entry(dll.clone()).or_default();
    match source {
        SourceKind::Image => {
            stats.images.insert(path.to_path_buf());
        }
        SourceKind::Library => {
            stats.libraries.insert(path.to_path_buf());
        }
    }

    // Count each dll!function once across normal imports, delay imports and
    // import-library declarations. Hints do not change a symbol's identity.
    let first_source = stats.functions.insert(function.clone());
    let missing = match classify(&dll, symbol) {
        Classification::Hle => {
            if first_source {
                stats.hle += 1;
            }
            false
        }
        Classification::Host => {
            if first_source {
                stats.host += 1;
            }
            census.strict
        }
        Classification::Unknown => {
            if first_source {
                stats.unknown += 1;
            }
            true
        }
    };
    if missing {
        if first_source {
            stats.missing += 1;
        }
        census
            .missing
            .entry((dll, function))
            .or_default()
            .insert(path.to_path_buf());
    }
}

/// Renders the aggregate without writing to stdout.
fn render(census: &Census, strict: bool, list_missing: bool) -> String {
    let mut out = String::new();
    line!(
        out,
        "{} images scanned, {} libraries scanned, {} unreadable",
        census.images,
        census.libraries,
        census.errors.len()
    );
    line!(
        out,
        "classification: HLE registry + host policy (unknown imports remain missing)"
    );
    line!(
        out,
        "strict: {} (host pass-through is missing coverage in strict mode)",
        if strict { "yes" } else { "no" }
    );
    for error in &census.errors {
        line!(out, "  skipped {error}");
    }

    line!(
        out,
        "\n{:<48} {:>6} {:>5} {:>5} {:>7} {:>7} {:>6} {:>8}",
        "dll",
        "funcs",
        "hle",
        "host",
        "unknown",
        "missing",
        "images",
        "libraries"
    );
    let mut totals = (0, 0, 0, 0, 0, 0, 0);
    for (dll, stats) in &census.dlls {
        line!(
            out,
            "{dll:<48} {:>6} {:>5} {:>5} {:>7} {:>7} {:>6} {:>8}",
            stats.functions.len(),
            stats.hle,
            stats.host,
            stats.unknown,
            stats.missing,
            stats.images.len(),
            stats.libraries.len()
        );
        totals.0 += stats.functions.len();
        totals.1 += stats.hle;
        totals.2 += stats.host;
        totals.3 += stats.unknown;
        totals.4 += stats.missing;
        totals.5 += stats.images.len();
        totals.6 += stats.libraries.len();
    }
    line!(
        out,
        "{:<48} {:>6} {:>5} {:>5} {:>7} {:>7} {:>6} {:>8}",
        "TOTAL",
        totals.0,
        totals.1,
        totals.2,
        totals.3,
        totals.4,
        totals.5,
        totals.6
    );

    if list_missing {
        let mut rows: Vec<_> = census
            .missing
            .iter()
            .map(|((dll, symbol), sources)| ((dll, symbol), sources.len()))
            .collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        line!(
            out,
            "\nmissing (unknown, plus host pass-through in strict mode; by source files)"
        );
        for ((dll, symbol), count) in rows {
            line!(out, "  {count:>4}  {dll}!{symbol}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use x2x_pe::{ImportEntry, ImportModule};

    fn named(hint: u16, name: &str) -> ImportEntry {
        ImportEntry {
            symbol: ImportSymbol::Name {
                hint,
                name: name.into(),
            },
            iat_slot_rva: 0,
        }
    }

    fn ordinal(ordinal: u16) -> ImportEntry {
        ImportEntry {
            symbol: ImportSymbol::Ordinal(ordinal),
            iat_slot_rva: 0,
        }
    }

    fn image(imports: Vec<ImportModule>, delay_imports: Vec<ImportModule>) -> ImageInfo {
        ImageInfo {
            machine: 0,
            characteristics: 0,
            timestamp: 0,
            subsystem: 0,
            dll_characteristics: 0,
            image_base: 0,
            size_of_image: 0,
            entry_rva: 0,
            stack_reserve: 0,
            stack_commit: 0,
            sections: Vec::new(),
            imports,
            delay_imports,
            exports: Vec::new(),
            tls: None,
            has_relocations: false,
            has_exception_table: false,
            has_load_config: false,
            codeview: None,
        }
    }

    #[test]
    fn deduplicates_symbols_ignoring_hint_and_includes_delay_imports() {
        let mut census = Census::default();
        let first = image(
            vec![ImportModule {
                dll: "Synthetic.dll".into(),
                entries: vec![named(1, "Api"), named(2, "Missing"), ordinal(42)],
            }],
            vec![ImportModule {
                dll: "SYNTHETIC.DLL".into(),
                entries: vec![named(99, "Api"), named(100, "Missing"), ordinal(42)],
            }],
        );
        let second = image(
            vec![ImportModule {
                dll: "synthetic.dll".into(),
                entries: vec![named(200, "Api"), named(300, "Missing")],
            }],
            Vec::new(),
        );
        tally_image(Path::new("a.exe"), &first, &mut census);
        tally_image(Path::new("b.exe"), &second, &mut census);

        let stats = &census.dlls["synthetic.dll"];
        assert_eq!(stats.functions.len(), 3);
        assert_eq!(stats.unknown, 3);
        assert_eq!(stats.missing, 3);
        assert_eq!(stats.hle, 0);
        assert_eq!(stats.host, 0);
        assert_eq!(stats.images.len(), 2);
        assert_eq!(census.missing.len(), 3);
        assert_eq!(
            census.missing[&("synthetic.dll".into(), FunctionKey::Name("Missing".into()))].len(),
            2
        );
    }

    #[test]
    fn named_hash_and_ordinal_are_different_symbols() {
        let mut census = Census::default();
        let info = image(
            vec![ImportModule {
                dll: "synthetic.dll".into(),
                entries: vec![named(1, "#42"), ordinal(42)],
            }],
            Vec::new(),
        );
        tally_image(Path::new("a.exe"), &info, &mut census);
        let stats = &census.dlls["synthetic.dll"];
        assert_eq!(stats.functions.len(), 2);
        let report = render(&census, false, true);
        assert!(report.contains("synthetic.dll!##42"));
        assert!(report.contains("synthetic.dll!#42"));
    }

    #[test]
    fn coff_declarations_are_counted_separately_from_images() {
        let mut census = Census::default();
        let library = ImportLibrary {
            imports: vec![x2x_pe::implib::LibImport {
                dll: "Synthetic.dll".into(),
                export: ImportSymbol::Name {
                    hint: 0,
                    name: "Api".into(),
                },
                kind: x2x_pe::implib::LibImportKind::Code,
            }],
            other_members: 0,
        };
        tally_library(Path::new("synthetic.lib"), &library, &mut census);
        let stats = &census.dlls["synthetic.dll"];
        assert_eq!(stats.functions.len(), 1);
        assert_eq!(stats.images.len(), 0);
        assert_eq!(stats.libraries.len(), 1);
        assert_eq!(stats.unknown, 1);
        assert_eq!(stats.missing, 1);
        let report = render(&census, true, true);
        assert!(report.contains("0 images scanned, 1 libraries scanned, 0 unreadable"));
        assert!(report.contains("strict: yes"));
        assert!(report.contains("hle"));
        assert!(report.contains("synthetic.dll!Api"));
    }

    #[test]
    fn missing_rows_sort_by_source_count_then_name() {
        let mut census = Census::default();
        for (path, name) in [
            ("a.exe", "Zeta"),
            ("a.exe", "Alpha"),
            ("b.exe", "Zeta"),
            ("b.exe", "Zeta"),
        ] {
            tally_symbol(
                Path::new(path),
                "synthetic.dll",
                &ImportSymbol::Name {
                    hint: 0,
                    name: name.into(),
                },
                SourceKind::Image,
                &mut census,
            );
        }
        let report = render(&census, false, true);
        let zeta = report.find("synthetic.dll!Zeta").unwrap();
        let alpha = report.find("synthetic.dll!Alpha").unwrap();
        assert!(zeta < alpha);
        assert!(report.contains("     2  synthetic.dll!Zeta"));
        assert!(report.contains("     1  synthetic.dll!Alpha"));
    }

    #[test]
    fn classifies_hle_and_host_imports_and_keeps_strict_host_gaps() {
        let mut census = Census::default();
        tally_symbol(
            Path::new("a.exe"),
            "xgameruntime.dll",
            &ImportSymbol::Name {
                hint: 0,
                name: "XGameRuntimeInitialize".into(),
            },
            SourceKind::Image,
            &mut census,
        );
        tally_symbol(
            Path::new("a.exe"),
            "kernel32.dll",
            &ImportSymbol::Name {
                hint: 0,
                name: "Sleep".into(),
            },
            SourceKind::Image,
            &mut census,
        );
        assert_eq!(census.dlls["xgameruntime.dll"].hle, 1);
        assert_eq!(census.dlls["kernel32.dll"].host, 1);
        assert_eq!(census.dlls["kernel32.dll"].missing, 0);
        assert_eq!(census.missing.len(), 0);

        let mut strict = Census {
            strict: true,
            ..Census::default()
        };
        tally_symbol(
            Path::new("b.exe"),
            "kernel32.dll",
            &ImportSymbol::Name {
                hint: 0,
                name: "Sleep".into(),
            },
            SourceKind::Image,
            &mut strict,
        );
        assert_eq!(strict.dlls["kernel32.dll"].host, 1);
        assert_eq!(strict.dlls["kernel32.dll"].missing, 1);
        assert_eq!(strict.missing.len(), 1);
    }

    #[test]
    fn explicit_paths_do_not_load_configuration() {
        let paths = vec![PathBuf::from("a"), PathBuf::from("b")];
        assert_eq!(default_paths(paths.clone()).unwrap(), paths);
    }
}
