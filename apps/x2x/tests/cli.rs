//! End-to-end tests for the read-only phase 1 CLI.
//!
//! Every fixture is synthesized here. No title files, GPU or network are used.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "x2x-cli-test-{}-{nanos}-{serial}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn x2x() -> Command {
    Command::new(env!("CARGO_BIN_EXE_x2x"))
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "x2x failed\nstdout:\n{}\nstderr:\n{}",
        stdout(output),
        stderr(output)
    );
}

fn put16(data: &mut [u8], at: usize, value: u16) {
    data[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(data: &mut [u8], at: usize, value: u64) {
    data[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// One-section AMD64 PE32+ DLL with regular imports, exports (including a
/// forwarder), TLS callbacks and an RSDS CodeView record.
fn synthetic_pe() -> Vec<u8> {
    const IMAGE_BASE: u64 = 0x1_8000_0000;
    let mut data = vec![0u8; 0x1200];
    data[..2].copy_from_slice(b"MZ");
    put32(&mut data, 0x3C, 0x40);
    data[0x40..0x44].copy_from_slice(b"PE\0\0");
    put16(&mut data, 0x44, 0x8664);
    put16(&mut data, 0x46, 1);
    put32(&mut data, 0x48, 0x1234_5678);
    put16(&mut data, 0x54, 240);
    put16(&mut data, 0x56, 0x2022);

    let opt = 0x58;
    put16(&mut data, opt, 0x20B);
    put32(&mut data, opt + 16, 0x1000);
    put32(&mut data, opt + 20, 0x1000);
    put64(&mut data, opt + 24, IMAGE_BASE);
    put32(&mut data, opt + 32, 0x1000);
    put32(&mut data, opt + 36, 0x200);
    put32(&mut data, opt + 56, 0x2000);
    put32(&mut data, opt + 60, 0x200);
    put16(&mut data, opt + 68, 14);
    put16(&mut data, opt + 70, 0x0160);
    put64(&mut data, opt + 72, 0x100_0000);
    put64(&mut data, opt + 80, 0x1000);
    put32(&mut data, opt + 108, 16);
    put32(&mut data, opt + 112, 0x1000); // export directory
    put32(&mut data, opt + 116, 0x100);
    put32(&mut data, opt + 112 + 8, 0x1100); // import directory
    put32(&mut data, opt + 116 + 8, 0x28);
    put32(&mut data, opt + 112 + 5 * 8, 0x1400); // base relocation directory
    put32(&mut data, opt + 116 + 5 * 8, 12);
    put32(&mut data, opt + 112 + 6 * 8, 0x1300); // debug directory
    put32(&mut data, opt + 116 + 6 * 8, 0x1C);
    put32(&mut data, opt + 112 + 9 * 8, 0x1200); // TLS directory
    put32(&mut data, opt + 116 + 9 * 8, 0x28);

    let section = opt + 240;
    data[section..section + 7].copy_from_slice(b".rdata\0");
    put32(&mut data, section + 8, 0x1000);
    put32(&mut data, section + 12, 0x1000);
    put32(&mut data, section + 16, 0x1000);
    put32(&mut data, section + 20, 0x200);
    put32(&mut data, section + 36, 0x4000_0040);

    let body = |rva: usize| 0x200 + rva - 0x1000;

    // Export directory and its tables. The second function forwards.
    put32(&mut data, body(0x1000) + 12, 0x1040);
    put32(&mut data, body(0x1000) + 16, 1);
    put32(&mut data, body(0x1000) + 20, 2);
    put32(&mut data, body(0x1000) + 24, 2);
    put32(&mut data, body(0x1000) + 28, 0x1080);
    put32(&mut data, body(0x1000) + 32, 0x1088);
    put32(&mut data, body(0x1000) + 36, 0x1090);
    data[body(0x1040)..body(0x1040) + 14].copy_from_slice(b"synthetic.dll\0");
    data[body(0x1060)..body(0x1060) + b"other.dll.Target\0".len()]
        .copy_from_slice(b"other.dll.Target\0");
    put32(&mut data, body(0x1080), 0x1700);
    put32(&mut data, body(0x1084), 0x1060);
    put32(&mut data, body(0x1088), 0x1098);
    put32(&mut data, body(0x108C), 0x10A8);
    put16(&mut data, body(0x1090), 0);
    put16(&mut data, body(0x1092), 1);
    data[body(0x1098)..body(0x1098) + 14].copy_from_slice(b"RegularExport\0");
    data[body(0x10A8)..body(0x10A8) + 16].copy_from_slice(b"ForwardedExport\0");

    // One normal import descriptor: a name and an ordinal.
    put32(&mut data, body(0x1100), 0x1180);
    put32(&mut data, body(0x1100) + 12, 0x11C0);
    put32(&mut data, body(0x1100) + 16, 0x11A0);
    put64(&mut data, body(0x1180), 0x11E0);
    put64(&mut data, body(0x1188), 0x8000_0000_0000_002A);
    put64(&mut data, body(0x11A0), 0x11E0);
    put64(&mut data, body(0x11A8), 0x8000_0000_0000_002A);
    data[body(0x11C0)..body(0x11C0) + b"SYNTHETIC.DLL\0".len()].copy_from_slice(b"SYNTHETIC.DLL\0");
    put16(&mut data, body(0x11E0), 7);
    data[body(0x11E2)..body(0x11E2) + b"SyntheticImport\0".len()]
        .copy_from_slice(b"SyntheticImport\0");

    // TLS directory and two callbacks followed by the null terminator.
    put64(&mut data, body(0x1200), IMAGE_BASE + 0x1700);
    put64(&mut data, body(0x1200) + 8, IMAGE_BASE + 0x1710);
    put64(&mut data, body(0x1200) + 16, IMAGE_BASE + 0x1720);
    put64(&mut data, body(0x1200) + 24, IMAGE_BASE + 0x1240);
    put64(&mut data, body(0x1240), IMAGE_BASE + 0x1700);
    put64(&mut data, body(0x1248), IMAGE_BASE + 0x1708);

    // IMAGE_DEBUG_DIRECTORY -> RSDS record.
    let pdb = b"synthetic.pdb\0";
    let rsds_len = 4 + 16 + 4 + pdb.len();
    put32(&mut data, body(0x1300) + 12, 2);
    put32(&mut data, body(0x1300) + 16, rsds_len as u32);
    put32(&mut data, body(0x1300) + 20, 0x1340);
    put32(&mut data, body(0x1300) + 24, body(0x1340) as u32);
    data[body(0x1340)..body(0x1340) + 4].copy_from_slice(b"RSDS");
    let guid = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x10, 0x32, 0x54, 0x76, 0x98, 0xBA, 0xDC,
        0xFE,
    ];
    data[body(0x1344)..body(0x1354)].copy_from_slice(&guid);
    put32(&mut data, body(0x1354), 9);
    data[body(0x1358)..body(0x1358) + pdb.len()].copy_from_slice(pdb);

    // One harmless DIR64 relocation lets Windows rebase the inert DLL if its
    // preferred base is occupied. The target qword is synthetic zero data.
    put32(&mut data, body(0x1400), 0x1000);
    put32(&mut data, body(0x1400) + 4, 12);
    put16(&mut data, body(0x1400) + 8, (10 << 12) | 0x700);
    put16(&mut data, body(0x1400) + 10, 0);
    data
}

fn synthetic_mappable_pe() -> Vec<u8> {
    let mut data = synthetic_pe();
    let opt = 0x58;
    // Keep imports and base relocations only. Optional TLS/export/debug
    // directories belong to the inspection fixture, not the mapping contract.
    for index in 0..16 {
        if index == 1 || index == 5 {
            continue;
        }
        put32(&mut data, opt + 112 + index * 8, 0);
        put32(&mut data, opt + 116 + index * 8, 0);
    }
    data
}

fn import_object(
    import_type: u16,
    name_type: u16,
    ordinal_or_hint: u16,
    symbol: &str,
    dll: &str,
) -> Vec<u8> {
    let mut strings = Vec::new();
    for value in [symbol, dll] {
        strings.extend_from_slice(value.as_bytes());
        strings.push(0);
    }
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0x8664u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
    out.extend_from_slice(&ordinal_or_hint.to_le_bytes());
    out.extend_from_slice(&(import_type | name_type << 2).to_le_bytes());
    out.extend_from_slice(&strings);
    out
}

fn archive_member(name: &str, bytes: &[u8]) -> Vec<u8> {
    assert!(name.len() <= 16);
    let mut out = vec![b' '; 60];
    out[..name.len()].copy_from_slice(name.as_bytes());
    let size = bytes.len().to_string();
    out[48..48 + size.len()].copy_from_slice(size.as_bytes());
    out[58] = b'`';
    out[59] = b'\n';
    out.extend_from_slice(bytes);
    if bytes.len() % 2 == 1 {
        out.push(b'\n');
    }
    out
}

fn synthetic_lib() -> Vec<u8> {
    let code = import_object(0, 1, 7, "SyntheticExport", "SYNTHETIC.dll");
    let ordinal = import_object(1, 0, 42, "ignored", "synthetic.dll");
    let constant = import_object(2, 1, 0, "ConstantExport", "other.dll");
    let mut object = Vec::new();
    object.extend_from_slice(&0x8664u16.to_le_bytes());
    object.extend_from_slice(&0u16.to_le_bytes());
    object.resize(20, 0);
    let mut out = b"!<arch>\n".to_vec();
    for (name, bytes) in [
        ("synthetic.dll/", code.clone()),
        ("synthetic.dll/", code),
        ("synthetic.dll/", ordinal),
        ("other.dll/", constant),
        ("object.obj/", object),
    ] {
        out.extend_from_slice(&archive_member(name, &bytes));
    }
    out
}

#[test]
fn version_without_a_command_still_works() {
    let output = x2x().output().unwrap();
    assert_success(&output);
    assert!(stdout(&output).starts_with("x2x "));
}

#[test]
fn inspect_prints_complete_synthetic_image_facts_without_modifying_it() {
    let temp = TempDir::new();
    let bytes = synthetic_pe();
    let path = temp.write("synthetic.exe", &bytes);
    let output = x2x()
        .arg("inspect")
        .arg(&path)
        .args(["--imports", "--exports"])
        .output()
        .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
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
        ".rdata",
        "file 0x00000200",
        "imports        2 functions from 1 DLLs",
        "name SyntheticImport (hint 7, IAT RVA 0x11a0)",
        "ordinal #42 (IAT RVA 0x11a8)",
        "delay imports  0 functions from 0 DLLs",
        "exports        2",
        "RegularExport  RVA 0x1700",
        "ForwardedExport -> other.dll.Target",
        "directory RVA 0x1200",
        "callbacks VA  0x180001240",
        "[0] RVA 0x1700",
        "[1] RVA 0x1708",
        "pdb           synthetic.pdb",
        "guid          67452301-AB89-EFCD-1032-547698BADCFE",
        "age           9",
        "symbol key    67452301AB89EFCD1032547698BADCFE9",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn inspect_summary_omits_symbol_lists_unless_requested() {
    let temp = TempDir::new();
    let path = temp.write("synthetic.exe", &synthetic_pe());
    let output = x2x().arg("inspect").arg(&path).output().unwrap();
    assert_success(&output);
    let text = stdout(&output);
    assert!(text.contains("imports        2 functions from 1 DLLs"));
    assert!(text.contains("exports        2"));
    assert!(text.contains("TLS\n"));
    assert!(text.contains("CodeView\n"));
    assert!(!text.contains("SyntheticImport"));
    assert!(!text.contains("RegularExport"));
}

#[test]
fn inspect_names_a_malformed_input_in_its_error() {
    let temp = TempDir::new();
    let path = temp.write("broken.exe", b"MZ truncated");
    let output = x2x().arg("inspect").arg(&path).output().unwrap();
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("parsing"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn census_keeps_the_single_path_form_and_classifies_unknown_imports() {
    let temp = TempDir::new();
    let bytes = synthetic_pe();
    let path = temp.write("synthetic.exe", &bytes);
    let output = x2x()
        .arg("census")
        .arg(&path)
        .args(["--strict", "--missing"])
        .output()
        .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
        "1 images scanned, 0 libraries scanned, 0 unreadable",
        "classification: HLE registry + host policy (unknown imports remain missing)",
        "strict: yes",
        "synthetic.dll",
        "unknown",
        "missing",
        "synthetic.dll!SyntheticImport",
        "synthetic.dll!#42",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    let row = text
        .lines()
        .find(|line| line.starts_with("synthetic.dll"))
        .unwrap();
    assert!(row.contains("2") && row.contains("0") && row.contains("1"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn census_walks_directories_for_pe_and_coff_and_survives_bad_files() {
    let temp = TempDir::new();
    let image = temp.write("nested/images/synthetic.exe", &synthetic_pe());
    temp.write("nested/libs/synthetic.lib", &synthetic_lib());
    temp.write("nested/broken.exe", b"MZ truncated");
    temp.write("nested/broken.lib", b"!<arch>\ntruncated");
    temp.write("nested/notes.txt", b"not a binary");

    let output = x2x()
        .arg("census")
        .arg(temp.path().join("nested"))
        .arg(&image) // overlapping root must not double-count the image
        .arg("--missing")
        .output()
        .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("1 images scanned, 1 libraries scanned, 2 unreadable"),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("  skipped ") && line.contains("broken.exe:")),
        "{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.starts_with("  skipped ") && line.contains("broken.lib:")),
        "{text}"
    );
    for expected in [
        "synthetic.dll!SyntheticImport",
        "synthetic.dll!#42",
        "synthetic.dll!SyntheticExport",
        "other.dll!ConstantExport",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
}

#[test]
fn census_accepts_a_valid_non_binary_and_fails_for_a_missing_root() {
    let temp = TempDir::new();
    let text_path = temp.write("notes.txt", b"nothing to scan");
    let output = x2x().arg("census").arg(&text_path).output().unwrap();
    assert_success(&output);
    assert!(stdout(&output).contains("0 images scanned, 0 libraries scanned, 0 unreadable"));

    let missing = temp.path().join("does-not-exist");
    let output = x2x().arg("census").arg(&missing).output().unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains(&missing.display().to_string()));
}

#[test]
fn lib_exports_prints_counts_and_can_list_every_symbol_and_kind() {
    let temp = TempDir::new();
    let bytes = synthetic_lib();
    let path = temp.write("synthetic.lib", &bytes);
    let summary = x2x().arg("lib-exports").arg(&path).output().unwrap();
    assert_success(&summary);
    let summary = stdout(&summary);
    assert!(
        summary.contains("3 exports from 2 DLLs (1 other members)"),
        "{summary}"
    );
    assert!(!summary.contains("synthetic.dll!SyntheticExport"));

    let list = x2x()
        .arg("lib-exports")
        .arg(&path)
        .arg("--list")
        .output()
        .unwrap();
    assert_success(&list);
    let list = stdout(&list);
    for expected in [
        "synthetic.dll!SyntheticExport  [code]",
        "synthetic.dll!#42  [data]",
        "other.dll!ConstantExport  [const]",
    ] {
        assert!(list.contains(expected), "missing {expected:?} in:\n{list}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn lib_exports_rejects_a_non_archive_with_the_path_in_the_error() {
    let temp = TempDir::new();
    let path = temp.write("not-a-library.lib", b"not an archive");
    let output = x2x().arg("lib-exports").arg(&path).output().unwrap();
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("parsing"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn config_loads_paths_and_checks_them_without_creating_directories() {
    let temp = TempDir::new();
    let game = temp.write("game/placeholder", b"");
    let game_dir = game.parent().unwrap().to_path_buf();
    let title = temp.write("title/placeholder", b"");
    let title_dir = title.parent().unwrap().to_path_buf();
    let cache = temp.path().join("cache-not-created");
    let data = temp.path().join("data-not-created");
    let config = temp.write(
        "x2x.toml",
        format!(
            "[paths]\ngame_dir = {:?}\ncache_dir = {:?}\ndata_dir = {:?}\ntest_titles = [{:?}]\n",
            toml_path(&game_dir),
            toml_path(&cache),
            toml_path(&data),
            toml_path(&title_dir),
        )
        .as_bytes(),
    );
    let output = x2x()
        .arg("config")
        .env("X2X_CONFIG", &config)
        .env("X2X_GAME_DIR", &game_dir)
        .env("X2X_CACHE_DIR", &cache)
        .env("X2X_DATA_DIR", &data)
        .env("X2X_TEST_TITLES", &title_dir)
        .output()
        .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains(&format!("game_dir       {}", game_dir.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("cache_dir      {}", cache.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("data_dir       {}", data.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!("test_title     {}", title_dir.display())),
        "{text}"
    );
    assert!(text.contains("(does not exist)"), "{text}");
    assert!(text.contains("path policy   ok"), "{text}");
    assert!(!cache.exists());
    assert!(!data.exists());
}

#[test]
fn config_fails_cleanly_when_an_output_path_is_inside_the_repository() {
    let temp = TempDir::new();
    let game = temp.write("game/placeholder", b"");
    let config = temp.write("x2x.toml", b"[paths]\n");
    let forbidden = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("forbidden-cache");
    let output = x2x()
        .arg("config")
        .env("X2X_CONFIG", &config)
        .env("X2X_GAME_DIR", game.parent().unwrap())
        .env("X2X_CACHE_DIR", &forbidden)
        .env("X2X_DATA_DIR", temp.path().join("data"))
        .env("X2X_TEST_TITLES", "")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stdout(&output).contains("POLICY VIOLATION:"));
    assert!(stderr(&output).contains("path problem"));
    assert!(!forbidden.exists());
}

fn synthetic_fspx_part() -> Vec<u8> {
    synthetic_fspx_part_with(&[0xbf81_0000]) // s_endpgm
}

fn synthetic_fspx_part_with(code: &[u32]) -> Vec<u8> {
    const HEADER: usize = 0x10;
    const ENTRIES: usize = 3;
    const PACKET: usize = HEADER + ENTRIES * 16;
    const PACKET_BYTES: usize = 0x1c;
    const CODE: usize = PACKET + PACKET_BYTES;
    let code_bytes = code.len() * 4;
    let meta = CODE + code_bytes;
    const META_BYTES: usize = 0x18;
    let total = meta + META_BYTES;

    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"FSPX");
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(ENTRIES as u32).to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    for (kind, offset, size) in [
        (0u32, PACKET as u32, PACKET_BYTES as u32),
        (6, CODE as u32, code_bytes as u32),
        (7, meta as u32, META_BYTES as u32),
    ] {
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
    }
    out.resize(PACKET + PACKET_BYTES, 0);
    for (index, value) in [1u16, 1, 1].into_iter().enumerate() {
        put16(&mut out, PACKET + 0x0c + 2 * index, value);
    }
    put16(&mut out, PACKET + 0x12, 1 << 4); // wave32
    for word in code {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(&0x403u32.to_le_bytes());
    out.extend_from_slice(&4u32.to_le_bytes()); // metadata size - 0x14
    out.extend_from_slice(&(code.len() as u32).to_le_bytes()); // code dwords
    out.extend_from_slice(&0u64.to_le_bytes());
    out.extend_from_slice(&[0x40, 0, 0, 0]);
    out
}

fn synthetic_shader_container() -> Vec<u8> {
    synthetic_shader_container_with(synthetic_fspx_part())
}

fn synthetic_shader_container_with(part: Vec<u8>) -> Vec<u8> {
    let table = 0x20 + 4;
    let total = table + 8 + part.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"DXBC");
    out.extend_from_slice(&[0xab; 16]);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&(table as u32).to_le_bytes());
    out.extend_from_slice(b"ACCC");
    out.extend_from_slice(&(part.len() as u32).to_le_bytes());
    out.extend_from_slice(&part);
    out
}

fn command_with_cache(temp: &TempDir, args: &[&str]) -> Command {
    let config = temp.write("tool-config.toml", b"[paths]\n");
    let mut command = x2x();
    command
        .args(args)
        .env("X2X_CONFIG", &config)
        .env("X2X_GAME_DIR", temp.path())
        .env("X2X_CACHE_DIR", temp.path().join("cache"))
        .env("X2X_DATA_DIR", temp.path().join("data"))
        .env("X2X_TEST_TITLES", "");
    command
}

#[test]
fn shader_info_extracts_and_disassembles_native_gfx10_on_the_cpu() {
    let temp = TempDir::new();
    let mut archive = b"synthetic-prefix".to_vec();
    archive.extend_from_slice(&synthetic_shader_container());
    let path = temp.write("shaders.bin", &archive);
    let output = x2x()
        .arg("shader-info")
        .arg(&path)
        .arg("--disasm")
        .output()
        .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
        "native programs: 1",
        "ACCC: Cs, wave32, 8 VGPRs, 4 code bytes",
        "s_endpgm",
        "shaders: 1, malformed candidates: 0",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), archive);
}

#[test]
fn translate_list_is_read_only_and_reports_bounded_dxil_emission() {
    let temp = TempDir::new();
    let bytes = synthetic_shader_container();
    let path = temp.write("shaders.bin", &bytes);
    let output = command_with_cache(
        &temp,
        &["translate", path.to_str().unwrap(), "--list", "--jobs", "2"],
    )
    .output()
    .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
        "mode: read-only list",
        "deterministic SM 6.6 DXIL emission",
        "native programs: 1",
        "DXIL: 1 emitted, 0 unsupported",
        "shaders: 1, selected: 1",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!temp.path().join("cache").exists());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn translate_cache_writes_host_dxbc_outside_the_repo_and_hits() {
    let temp = TempDir::new();
    let bytes = synthetic_shader_container();
    let path = temp.write("shaders.bin", &bytes);
    let cache = temp.path().join("cache");
    let args = [
        "translate",
        path.to_str().unwrap(),
        "--cache",
        "--jobs",
        "2",
    ];
    let first = command_with_cache(&temp, &args).output().unwrap();
    assert_success(&first);
    let text = stdout(&first);
    for expected in [
        "mode: DXIL translation cache",
        "cache: 1 DXIL containers written, 0 hits",
        "DXIL: 1 emitted, 0 unsupported",
        "native programs translated: 1, unsupported: 0",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    let cache_dir = cache.join("shaders/translations");
    let entries: Vec<_> = std::fs::read_dir(&cache_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    let cached = std::fs::read(&entries[0]).unwrap();
    let container = x2x_shader::Container::parse(&cached).unwrap();
    let program =
        x2x_shader::DxilProgram::parse(container.part(x2x_shader::FourCC::DXIL).unwrap().data)
            .unwrap();
    assert_eq!(program.kind, x2x_shader::ShaderKind::Compute);

    let second = command_with_cache(&temp, &args).output().unwrap();
    assert_success(&second);
    assert!(stdout(&second).contains("cache: 0 DXIL containers written, 1 hits"));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn translate_warm_filters_by_digest_and_reports_a_bad_hash_file() {
    let temp = TempDir::new();
    let path = temp.write("shaders.bin", &synthetic_shader_container());
    let hashes = temp.write("hashes.txt", b"abababababababababababababababab\n");
    let selected = command_with_cache(
        &temp,
        &[
            "translate",
            path.to_str().unwrap(),
            "--warm",
            hashes.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_success(&selected);
    assert!(stdout(&selected).contains("shaders: 1, selected: 1"));

    let unmatched = temp.write("unmatched.txt", b"0123456789abcdef\n");
    let skipped = command_with_cache(
        &temp,
        &[
            "translate",
            path.to_str().unwrap(),
            "--list",
            "--warm",
            unmatched.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_success(&skipped);
    assert!(stdout(&skipped).contains("shaders: 1, selected: 0"));

    let bad = temp.write("bad-hashes.txt", b"not-a-digest\n");
    let output = command_with_cache(
        &temp,
        &[
            "translate",
            path.to_str().unwrap(),
            "--warm",
            bad.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("invalid shader digest"));
    assert!(stderr(&output).contains("bad-hashes.txt:1"));
}

#[test]
fn shaders_caches_dxil_and_writes_an_external_untranslated_list() {
    let temp = TempDir::new();
    let path = temp.write("shaders.bin", &synthetic_shader_container());
    let list = temp.path().join("untranslated.txt");
    let output = command_with_cache(
        &temp,
        &[
            "shaders",
            path.to_str().unwrap(),
            "--jobs",
            "2",
            "--list",
            list.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("native programs translated: 1, unsupported: 0"),
        "{text}"
    );
    assert!(
        text.contains(&format!("untranslated list: {}", list.display())),
        "{text}"
    );
    let report = std::fs::read_to_string(&list).unwrap();
    assert!(report.starts_with("# unsupported native GFX10 programs\n"));
    assert_eq!(report.lines().count(), 2);
    assert!(temp.path().join("cache/shaders/translations").is_dir());
}

#[test]
fn shaders_lists_only_genuinely_unsupported_native_programs() {
    let temp = TempDir::new();
    let bytes = synthetic_shader_container_with(synthetic_fspx_part_with(&[
        0xbfed_0000, // undefined SOPP opcode
        0xbf81_0000, // s_endpgm
    ]));
    let path = temp.write("unsupported.bin", &bytes);
    let list = temp.path().join("unsupported.txt");
    let output = command_with_cache(
        &temp,
        &[
            "shaders",
            path.to_str().unwrap(),
            "--list",
            list.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    assert!(
        text.contains("native programs translated: 0, unsupported: 1"),
        "{text}"
    );
    let report = std::fs::read_to_string(&list).unwrap();
    assert!(report.contains("abababababababababababababababab"));
    assert!(report.contains("ACCC[0]"));
    assert!(report.contains("unknown opcode"), "{report}");
    assert_eq!(
        std::fs::read_dir(temp.path().join("cache/shaders/translations"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn shaders_refuses_an_untranslated_list_inside_the_source_tree() {
    let temp = TempDir::new();
    let path = temp.write("shaders.bin", &synthetic_shader_container());
    let forbidden = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("forbidden-untranslated.txt");
    let output = command_with_cache(
        &temp,
        &[
            "shaders",
            path.to_str().unwrap(),
            "--list",
            forbidden.to_str().unwrap(),
        ],
    )
    .output()
    .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("inside the source tree"));
    assert!(!forbidden.exists());
    assert!(!temp.path().join("cache").exists());
}

#[test]
fn validate_uses_the_dxil_validator_or_reports_it_unavailable() {
    let temp = TempDir::new();
    let path = temp.write("shaders.bin", &synthetic_shader_container());
    let output = command_with_cache(&temp, &["translate", path.to_str().unwrap(), "--validate"])
        .output()
        .unwrap();
    if output.status.success() {
        assert!(
            stdout(&output).contains("DXIL: 1 emitted, 0 unsupported"),
            "{}",
            stdout(&output)
        );
    } else {
        assert!(
            stderr(&output).contains("dxil validator unavailable"),
            "{}",
            stderr(&output)
        );
    }
    assert!(!temp.path().join("cache").exists());
}

#[test]
fn unavailable_pipeline_and_warm_backends_fail_without_writing_cache() {
    let temp = TempDir::new();
    let path = temp.write("shaders.bin", &synthetic_shader_container());
    for (args, expected) in [
        (
            vec!["translate", path.to_str().unwrap(), "--pipelines"],
            "host pipeline creation is unavailable",
        ),
        (
            vec!["warm", "--jobs", "2", "--limit", "1", "--again", "--used"],
            "host pipeline warming is unavailable",
        ),
    ] {
        let output = command_with_cache(&temp, &args).output().unwrap();
        assert!(!output.status.success(), "unexpected success for {args:?}");
        assert!(
            stderr(&output).contains(expected),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    assert!(!temp.path().join("cache").exists());
}

#[test]
fn synthetic_replay_round_trips_and_reports_corrupted_results() {
    use x2x::synthetic_replay::{Command, Frame};

    let temp = TempDir::new();
    let mut frame = Frame::new((0u8..32).collect());
    frame.push(Command::Fill {
        target: 2..8,
        value: 0xa5,
    });
    frame.push(Command::Copy {
        source: 0..6,
        destination: 3,
    });
    frame.push(Command::Xor {
        target: 8..16,
        mask: 0x5a,
    });
    let recording = frame.record().unwrap();
    let encoded = recording.encode();
    let path = temp.write("capture/frame.x2xr", &encoded);
    let output = x2x()
        .arg("replay")
        .arg(path.parent().unwrap())
        .args(["--loops", "2"])
        .output()
        .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
        "x2x-title synthetic CPU replay (not D3D12/GPU replay)",
        "commands: 3",
        "memory: 32 bytes",
        "loop 1: byte-for-byte match (32 bytes)",
        "loop 2: byte-for-byte match (32 bytes)",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }

    let mut corrupted = encoded;
    let last = corrupted.len() - 1;
    corrupted[last] ^= 1;
    std::fs::write(&path, corrupted).unwrap();
    let output = x2x()
        .arg("replay")
        .arg(path.parent().unwrap())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("replay differs at byte"));
}

#[cfg(windows)]
#[test]
fn run_without_execute_maps_and_binds_a_synthetic_image_only() {
    let temp = TempDir::new();
    let bytes = synthetic_mappable_pe();
    let path = temp.write("title.exe", &bytes);
    let output = command_with_cache(
        &temp,
        &[
            "run",
            path.to_str().unwrap(),
            "--unimplemented",
            "zero",
            "--console",
            "series-s",
            "--",
            "-synthetic-argument",
        ],
    )
    .output()
    .unwrap();
    assert_success(&output);
    let text = stdout(&output);
    for expected in [
        "console: SeriesS",
        "title arguments: 1",
        "mapped base: 0x",
        "imports: 0 runtime, 0 host, 0 title, 2 unimplemented",
        "execution: disabled",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(temp.path().join("cache/images").is_dir());

    let strict = command_with_cache(&temp, &["run", path.to_str().unwrap(), "--strict"])
        .output()
        .unwrap();
    assert!(!strict.status.success());
    assert!(stderr(&strict).contains("strict binding left 2 unimplemented imports"));
}

#[cfg(windows)]
#[test]
fn execute_initializes_runtime_then_rejects_an_image_without_an_entry_point() {
    let temp = TempDir::new();
    let mut bytes = synthetic_mappable_pe();
    put32(&mut bytes, 0x58 + 16, 0);
    let path = temp.write("title.exe", &bytes);
    let output = command_with_cache(&temp, &["run", path.to_str().unwrap(), "--execute"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("image has no entry point"));
    assert!(stdout(&output).contains("mapped base: 0x"));
    assert!(temp.path().join("cache/images").is_dir());
    assert!(temp.path().join("data").is_dir());
    assert!(temp.path().join("data/default/temp").is_dir());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

fn toml_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}
