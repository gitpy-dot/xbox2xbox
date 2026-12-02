//! CPU-only shader inventory and deterministic host-shader caching.
//!
//! Native GFX10 programs supported by `x2x-shader::emit` are translated to
//! SM 6.6 DXBC containers outside the repository. Unsupported programs remain
//! explicit typed failures; validation and host-pipeline warming require their
//! separate backends and are never represented as completed work.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, atomic::AtomicUsize};
use std::thread;

use anyhow::{Context, Result, bail, ensure};
use x2x_core::{Config, ensure_outside_repo};
use x2x_shader::{TRANSLATOR_VERSION, emit};

use crate::line;
use crate::shader_info::{Inspection, MAX_FILE_BYTES, ShaderInfo, collect_files, inspect_bytes};

const CACHE_SUBDIR: &str = "shaders/translations";
const MIN_HASH_LEN: usize = 8;
const MAX_HASH_LEN: usize = 64;
const PUBLISH_ATTEMPTS: u64 = 128;

#[derive(Debug, Clone)]
pub struct TranslateOptions {
    pub validate: bool,
    pub pipelines: bool,
    pub list: bool,
    pub jobs: usize,
    pub cache: bool,
    pub warm: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ShadersOptions {
    pub jobs: usize,
    pub list: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct WarmOptions {
    pub jobs: usize,
    pub limit: Option<usize>,
    pub again: bool,
    pub used: bool,
}

struct FileAnalysis {
    path: PathBuf,
    inspections: Vec<Inspection>,
    error: Option<String>,
    skipped_large: bool,
}

#[derive(Default)]
struct Totals {
    file_errors: usize,
    large_files: usize,
    shaders: usize,
    malformed: usize,
    native_errors: usize,
    selected: usize,
    translated: usize,
    unsupported: usize,
    cache_hits: usize,
    cache_writes: usize,
}

#[derive(Default)]
struct Translation {
    indices: Vec<usize>,
    containers: Vec<Vec<u8>>,
    errors: Vec<String>,
}

#[derive(Default)]
struct CacheResult {
    hits: usize,
    writes: usize,
}

/// Runs shader inventory or host-shader cache warming.
pub fn run_translate(paths: Vec<PathBuf>, options: TranslateOptions) -> Result<()> {
    ensure!(
        options.jobs > 0,
        "translation jobs must be greater than zero"
    );
    if options.pipelines {
        bail!("host pipeline creation is unavailable: no D3D12 pipeline backend is connected");
    }
    #[cfg(not(windows))]
    if options.validate {
        bail!("DXIL validation needs dxil.dll, which only Windows provides");
    }
    #[cfg(windows)]
    let mut validator = if options.validate {
        let path = emit::validator::Validator::default_path();
        Some(
            emit::validator::Validator::load(path.as_deref())
                .map_err(|error| anyhow::anyhow!("dxil validator unavailable: {error}"))?,
        )
    } else {
        None
    };

    let paths = paths_or_game(paths)?;
    let hashes = options.warm.as_deref().map(read_hashes).transpose()?;
    let cache_mode = !options.list && (options.cache || hashes.is_some());
    let cache_root = if cache_mode {
        Some(Config::load()?.cache_subdir(CACHE_SUBDIR)?)
    } else {
        None
    };
    let files = collect_files(&paths)?;
    let analyses = analyze_files(&files, options.jobs);
    let mut totals = Totals::default();

    println!(
        "backend: deterministic SM 6.6 DXIL emission (vertex, pixel, compute and mesh programs)"
    );
    println!(
        "mode: {}",
        if options.list {
            "read-only list"
        } else if cache_mode {
            "DXIL translation cache"
        } else {
            "translation report"
        }
    );
    println!("jobs: {}", options.jobs);
    if let Some(root) = &cache_root {
        println!("cache: {}", root.display());
    }

    for analysis in analyses {
        if let Some(error) = analysis.error {
            totals.file_errors += 1;
            println!("skipped {}: {error}", analysis.path.display());
            continue;
        }
        if analysis.skipped_large {
            totals.large_files += 1;
            continue;
        }
        for inspection in analysis.inspections {
            match inspection {
                Inspection::Malformed(error) => {
                    totals.malformed += 1;
                    println!(
                        "{}: malformed DXBC candidate: {error}",
                        analysis.path.display()
                    );
                }
                Inspection::Found(info) => {
                    totals.shaders += 1;
                    totals.native_errors += info.native_errors.len();
                    if let Some(hashes) = &hashes {
                        let digest = digest_hex(&info);
                        if !hashes.iter().any(|hash| digest.starts_with(hash)) {
                            continue;
                        }
                    }
                    totals.selected += 1;
                    print_summary(&analysis.path, &info);
                    for error in &info.native_errors {
                        println!("  native error: {error}");
                    }
                    let translation = translate_info(&info);
                    #[cfg(windows)]
                    let translation = match validator.as_mut() {
                        Some(validator) => validate_translation(validator, translation),
                        None => translation,
                    };
                    totals.translated += translation.containers.len();
                    totals.unsupported += translation.errors.len();
                    if let Some(root) = &cache_root {
                        let cached = cache_translation(root, &info, &translation)?;
                        totals.cache_writes += cached.writes;
                        totals.cache_hits += cached.hits;
                        println!(
                            "  cache: {} DXIL containers written, {} hits",
                            cached.writes, cached.hits
                        );
                    }
                    println!(
                        "  DXIL: {} emitted, {} unsupported",
                        translation.containers.len(),
                        translation.errors.len()
                    );
                    for error in translation.errors {
                        println!("  unsupported: {error}");
                    }
                }
            }
        }
    }

    println!(
        "shaders: {shaders}, selected: {selected}, malformed: {malformed}, native errors: {native_errors}, file errors: {file_errors}, large files skipped: {large_files}",
        shaders = totals.shaders,
        selected = totals.selected,
        malformed = totals.malformed,
        native_errors = totals.native_errors,
        file_errors = totals.file_errors,
        large_files = totals.large_files,
    );
    if cache_mode {
        println!(
            "cache results: {} DXIL files written, {} hits; native programs translated: {}, unsupported: {}",
            totals.cache_writes, totals.cache_hits, totals.translated, totals.unsupported
        );
    }
    Ok(())
}

/// Translates every supported native program, caches complete host containers,
/// and writes only genuinely unsupported programs to the optional list.
pub fn run_shaders(paths: Vec<PathBuf>, options: ShadersOptions) -> Result<()> {
    ensure!(
        options.jobs > 0,
        "translation jobs must be greater than zero"
    );
    if let Some(path) = &options.list {
        ensure_outside_repo(path)
            .context("refusing untranslated-list path inside the source tree")?;
    }
    let paths = paths_or_game(paths)?;
    let cache_root = Config::load()?.cache_subdir(CACHE_SUBDIR)?;
    let files = collect_files(&paths)?;
    let analyses = analyze_files(&files, options.jobs);
    let mut totals = Totals::default();
    let mut untranslated = String::from(
        "# unsupported native GFX10 programs\n# digest<TAB>source<TAB>program<TAB>reason\n",
    );

    println!(
        "backend: deterministic SM 6.6 DXIL emission (vertex, pixel, compute and mesh programs)"
    );
    println!("mode: DXIL translation cache");
    println!("jobs: {}", options.jobs);
    println!("cache: {}", cache_root.display());

    for analysis in analyses {
        if let Some(error) = analysis.error {
            totals.file_errors += 1;
            println!("skipped {}: {error}", analysis.path.display());
            continue;
        }
        if analysis.skipped_large {
            totals.large_files += 1;
            continue;
        }
        for inspection in analysis.inspections {
            match inspection {
                Inspection::Malformed(error) => {
                    totals.malformed += 1;
                    println!(
                        "{}: malformed DXBC candidate: {error}",
                        analysis.path.display()
                    );
                }
                Inspection::Found(info) => {
                    totals.shaders += 1;
                    totals.selected += 1;
                    totals.native_errors += info.native_errors.len();
                    print_summary(&analysis.path, &info);
                    let translation = translate_info(&info);
                    totals.translated += translation.containers.len();
                    totals.unsupported += translation.errors.len();
                    let cached = cache_translation(&cache_root, &info, &translation)?;
                    totals.cache_writes += cached.writes;
                    totals.cache_hits += cached.hits;
                    for error in &info.native_errors {
                        line!(
                            untranslated,
                            "{}\t{}\tcontainer\t{}",
                            digest_hex(&info),
                            analysis.path.display(),
                            error.replace('\t', " ")
                        );
                    }
                    for error in &translation.errors {
                        line!(
                            untranslated,
                            "{}\t{}\tnative\t{}",
                            digest_hex(&info),
                            analysis.path.display(),
                            error.replace('\t', " ")
                        );
                    }
                }
            }
        }
    }

    if let Some(path) = &options.list {
        publish_if_absent(path, untranslated.as_bytes())?;
        println!("untranslated list: {}", path.display());
    }
    println!(
        "shaders: {shaders}, malformed: {malformed}, native errors: {native_errors}, file errors: {file_errors}, large files skipped: {large_files}",
        shaders = totals.shaders,
        malformed = totals.malformed,
        native_errors = totals.native_errors,
        file_errors = totals.file_errors,
        large_files = totals.large_files,
    );
    println!(
        "cache results: {} DXIL files written, {} hits; native programs translated: {}, unsupported: {}",
        totals.cache_writes, totals.cache_hits, totals.translated, totals.unsupported
    );
    Ok(())
}

/// Reports that host pipeline warming cannot run without its real backend.
pub fn run_warm(options: WarmOptions) -> Result<()> {
    ensure!(
        options.jobs > 0,
        "pipeline warming jobs must be greater than zero"
    );
    if let Some(limit) = options.limit {
        ensure!(
            limit > 0,
            "pipeline warming limit must be greater than zero"
        );
    }
    bail!(
        "host pipeline warming is unavailable: no D3D12 pipeline backend or pipeline-book reader is connected (jobs={}, limit={:?}, again={}, used={})",
        options.jobs,
        options.limit,
        options.again,
        options.used
    )
}

/// Validates and signs every emitted container; rejected ones become errors.
#[cfg(windows)]
fn validate_translation(
    validator: &mut emit::validator::Validator,
    mut translation: Translation,
) -> Translation {
    let mut validated = Vec::with_capacity(translation.containers.len());
    for mut container in translation.containers.drain(..) {
        match validator.validate(&mut container) {
            Ok(()) => validated.push(container),
            Err(error) => translation.errors.push(format!("validation: {error}")),
        }
    }
    translation.containers = validated;
    translation
}

fn paths_or_game(paths: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if paths.is_empty() {
        let config = Config::load()?;
        Ok(vec![config.require_game_dir()?.to_path_buf()])
    } else {
        Ok(paths)
    }
}

fn read_hashes(path: &Path) -> Result<BTreeSet<String>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading shader hash file {}", path.display()))?;
    let mut hashes = BTreeSet::new();
    for (index, line) in text.lines().enumerate() {
        let token = line
            .split('#')
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .next();
        let Some(token) = token else { continue };
        let token = token
            .strip_prefix("0x")
            .or_else(|| token.strip_prefix("0X"))
            .unwrap_or(token);
        ensure!(
            (MIN_HASH_LEN..=MAX_HASH_LEN).contains(&token.len())
                && token.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid shader digest at {}:{}: {token}",
            path.display(),
            index + 1
        );
        hashes.insert(token.to_ascii_lowercase());
    }
    Ok(hashes)
}

fn analyze_files(files: &[PathBuf], jobs: usize) -> Vec<FileAnalysis> {
    let files = Arc::new(files.to_vec());
    let next = AtomicUsize::new(0);
    let workers = jobs.min(files.len()).max(1);
    thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let files = Arc::clone(&files);
            let next = &next;
            handles.push(scope.spawn(move || {
                let mut results = Vec::new();
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = files.get(index) else { break };
                    results.push((index, analyze_file(path)));
                }
                results
            }));
        }
        let mut results: Vec<_> = handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("shader analysis worker panicked"))
            .collect();
        results.sort_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, analysis)| analysis).collect()
    })
}

fn analyze_file(path: &Path) -> FileAnalysis {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return FileAnalysis {
                path: path.to_path_buf(),
                inspections: Vec::new(),
                error: Some(error.to_string()),
                skipped_large: false,
            };
        }
    };
    if metadata.len() > MAX_FILE_BYTES {
        return FileAnalysis {
            path: path.to_path_buf(),
            inspections: Vec::new(),
            error: None,
            skipped_large: true,
        };
    }
    match fs::read(path) {
        Ok(bytes) => FileAnalysis {
            path: path.to_path_buf(),
            inspections: inspect_bytes(&bytes),
            error: None,
            skipped_large: false,
        },
        Err(error) => FileAnalysis {
            path: path.to_path_buf(),
            inspections: Vec::new(),
            error: Some(error.to_string()),
            skipped_large: false,
        },
    }
}

fn print_summary(path: &Path, info: &ShaderInfo) {
    println!("{} +{:#x}", path.display(), info.offset);
    println!("  digest: {}", digest_hex(info));
    println!("  container: {}.{}", info.version.0, info.version.1);
    println!("  native programs: {}", info.natives.len());
    for native in &info.natives {
        println!(
            "    {}: {:?}, wave{}, {} VGPRs, {} code bytes",
            native.part,
            native.program.stage,
            if native.program.wave64 { 64 } else { 32 },
            native.program.vgprs,
            native.program.code.len()
        );
    }
}

fn digest_hex(info: &ShaderInfo) -> String {
    let mut out = String::with_capacity(32);
    for byte in info.digest {
        use std::fmt::Write as _;
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}

fn translate_info(info: &ShaderInfo) -> Translation {
    let mut translation = Translation::default();
    let Ok(container) = x2x_shader::Container::parse(&info.container) else {
        translation
            .errors
            .push(format!("container at +{:#x} does not parse", info.offset));
        return translation;
    };
    for (index, native) in info.natives.iter().enumerate() {
        match translate_native(&container, &native.program) {
            Ok(shader) => {
                translation.indices.push(index);
                translation.containers.push(shader.dxil);
            }
            Err(error) => translation
                .errors
                .push(format!("{}[{}]: {error}", native.part, index)),
        }
    }
    translation
}

/// The translator's stages for one native program, as the reference runs
/// them: spilled user data, structurisation, resource tracing, I/O raising,
/// then emission.
fn translate_native(
    container: &x2x_shader::Container<'_>,
    native: &x2x_shader::NativeProgram,
) -> Result<emit::HostShader, x2x_shader::ShaderError> {
    let program = x2x_shader::spill::build(native)?;
    let structured = x2x_shader::structure::structure(&program);
    let resources = x2x_shader::resource::track(
        &program,
        &native.layout,
        native.stage,
        structured.as_ref().ok(),
    )?;
    let raised = x2x_shader::io::raise(&program, native)?;
    let structured = structured?;
    emit::emit_with_retries(
        container,
        native,
        &program,
        &structured,
        &raised,
        &resources,
    )
}

fn cache_translation(
    root: &Path,
    info: &ShaderInfo,
    translation: &Translation,
) -> Result<CacheResult> {
    let mut result = CacheResult::default();
    for (&index, container) in translation.indices.iter().zip(&translation.containers) {
        let name = format!(
            "{}-{:016x}-{index}-v{}.dxbc",
            digest_hex(info),
            info.offset,
            TRANSLATOR_VERSION
        );
        if publish_if_absent(&root.join(name), container)? {
            result.writes += 1;
        } else {
            result.hits += 1;
        }
    }
    Ok(result)
}

/// Publishes a complete file without replacing a competing destination.
fn publish_if_absent(path: &Path, bytes: &[u8]) -> Result<bool> {
    ensure_outside_repo(path).context("refusing output path inside the source tree")?;
    match fs::metadata(path) {
        Ok(_) => {
            let existing = fs::read(path)
                .with_context(|| format!("reading existing output {}", path.display()))?;
            ensure!(
                existing == bytes,
                "refusing to replace differing output {}",
                path.display()
            );
            return Ok(false);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("checking output {}", path.display()));
        }
    }

    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .with_context(|| format!("creating output directory {}", parent.display()))?;
    ensure_outside_repo(path).context("refusing resolved output path inside the source tree")?;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..PUBLISH_ATTEMPTS {
        let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
        let staging = parent.join(format!(".x2x-tmp-{}-{serial}", std::process::id()));
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("creating {}", staging.display()));
            }
        };
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            match fs::hard_link(&staging, path) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    let existing = fs::read(path)?;
                    if existing == bytes {
                        Ok(false)
                    } else {
                        Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            "a differing output appeared for the same key",
                        ))
                    }
                }
                Err(error) => Err(error),
            }
        })();
        let _ = fs::remove_file(&staging);
        return result.with_context(|| format!("publishing {}", path.display()));
    }
    bail!(
        "could not create a unique staging file for {} after {PUBLISH_ATTEMPTS} attempts",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "x2x-shader-cli-test-{}-{nanos}-{serial}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn join(&self, relative: &str) -> PathBuf {
            self.0.join(relative)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// One synthetic FSPX compute program (`s_endpgm` only) in a container's
    /// DXIL part: the shape the container-level translator takes.
    fn fspx_container() -> Vec<u8> {
        let code = 0xbf81_0000u32.to_le_bytes();
        let mut packet = [0u8; 0x20];
        for (index, threads) in [1u16, 1, 1].iter().enumerate() {
            packet[0x0c + 2 * index..0x0e + 2 * index].copy_from_slice(&threads.to_le_bytes());
        }
        packet[0x12..0x14].copy_from_slice(&(1u16 << 4).to_le_bytes());
        // rsrc1: one VGPR granule; rsrc2: no system SGPRs.
        let mut metadata = [0u8; 0x18 + 32];
        metadata[0x18] = 0x43;
        metadata[8..12].copy_from_slice(&1u32.to_le_bytes());
        let entries: [(u32, &[u8]); 3] = [(0, &packet), (6, &code), (7, &metadata)];
        let mut blob = vec![0u8; 0x10 + 16 * 3];
        blob[..4].copy_from_slice(b"FSPX");
        blob[4..8].copy_from_slice(&1u32.to_le_bytes());
        blob[8..12].copy_from_slice(&3u32.to_le_bytes());
        let mut offset = 0x10 + 16 * 3;
        for (index, (kind, data)) in entries.iter().enumerate() {
            let at = 0x10 + 16 * index;
            blob[at..at + 4].copy_from_slice(&kind.to_le_bytes());
            blob[at + 4..at + 8].copy_from_slice(&(offset as u32).to_le_bytes());
            blob[at + 8..at + 12].copy_from_slice(&(data.len() as u32).to_le_bytes());
            offset += data.len();
        }
        for (_, data) in entries {
            blob.extend_from_slice(data);
        }
        let total = 0x20 + 4 + 8 + blob.len();
        let mut container = Vec::with_capacity(total);
        container.extend_from_slice(b"DXBC");
        container.extend_from_slice(&[0; 16]);
        container.extend_from_slice(&1u16.to_le_bytes());
        container.extend_from_slice(&0u16.to_le_bytes());
        container.extend_from_slice(&(total as u32).to_le_bytes());
        container.extend_from_slice(&1u32.to_le_bytes());
        container.extend_from_slice(&((0x20 + 4) as u32).to_le_bytes());
        container.extend_from_slice(b"DXIL");
        container.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        container.extend_from_slice(&blob);
        container
    }

    fn info(offset: usize) -> ShaderInfo {
        let container = fspx_container();
        let mut info = match inspect_bytes(&container).into_iter().next() {
            Some(Inspection::Found(info)) => info,
            other => panic!("synthetic container is not found: {other:?}"),
        };
        info.offset = offset;
        info.digest = [0xab; 16];
        info
    }

    #[test]
    fn hashes_accept_full_short_and_commented_digests() {
        let temp = TestDir::new();
        let path = temp.join("hashes.txt");
        fs::write(
            &path,
            "# comment\nABCDEF0123456789 0x1122334455667788\n\nnot-a-hash\n",
        )
        .unwrap();
        assert!(read_hashes(&path).is_err());

        fs::write(&path, "# comment\nABCDEF0123456789\n0x1122334455667788\n\n").unwrap();
        assert_eq!(
            read_hashes(&path).unwrap(),
            BTreeSet::from(["abcdef0123456789".into(), "1122334455667788".into(),])
        );
    }

    #[test]
    fn warm_rejects_nonpositive_worker_and_limit_values() {
        for options in [
            WarmOptions {
                jobs: 0,
                limit: None,
                again: false,
                used: false,
            },
            WarmOptions {
                jobs: 1,
                limit: Some(0),
                again: false,
                used: false,
            },
        ] {
            assert!(run_warm(options).is_err());
        }
    }

    #[test]
    fn translation_is_deterministic_and_cached_dxil_parses_as_compute() {
        let temp = TestDir::new();
        let source = info(16);
        let first = translate_info(&source);
        let second = translate_info(&source);
        assert_eq!(first.containers, second.containers);
        assert!(first.errors.is_empty());
        assert_eq!(first.indices, [0]);

        let root = temp.join("cache");
        let written = cache_translation(&root, &source, &first).unwrap();
        assert_eq!(written.writes, 1);
        assert_eq!(written.hits, 0);
        let hit = cache_translation(&root, &source, &second).unwrap();
        assert_eq!(hit.writes, 0);
        assert_eq!(hit.hits, 1);

        let entries: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 1);
        let bytes = fs::read(&entries[0]).unwrap();
        let container = x2x_shader::Container::parse(&bytes).unwrap();
        let program =
            x2x_shader::DxilProgram::parse(container.part(x2x_shader::FourCC::DXIL).unwrap().data)
                .unwrap();
        assert_eq!(program.kind, x2x_shader::ShaderKind::Compute);
    }

    #[test]
    fn cache_publication_is_atomic_idempotent_and_outside_the_repo() {
        let temp = TestDir::new();
        let path = temp.join("cache/key.txt");
        assert!(publish_if_absent(&path, b"complete").unwrap());
        assert!(!publish_if_absent(&path, b"complete").unwrap());
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert!(publish_if_absent(&path, b"different").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"complete");
        assert_eq!(fs::read_dir(&temp.0).unwrap().count(), 1);
    }

    #[test]
    fn cache_publication_refuses_the_source_tree_without_creating_files() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("forbidden-analysis-cache");
        assert!(publish_if_absent(&path, b"no").is_err());
        assert!(!path.exists());
    }

    #[test]
    fn digest_hex_is_lowercase_and_fixed_width() {
        assert_eq!(digest_hex(&info(0)), "abababababababababababababababab");
    }
}
