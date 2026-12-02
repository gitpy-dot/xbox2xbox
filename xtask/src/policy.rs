//! Rule #1, statically: the repository only ever contains small text files
//! that we wrote. See docs/asset-policy.md.
//!
//! This is an allowlist, not a blocklist: a file passes only if its name is
//! on the list, it is not too big, it is text, and it does not smuggle data
//! inside text (long hex/base64 runs).

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

const MAX_FILE_SIZE: usize = 640 * 1024;
const MAX_ENCODED_RUN: usize = 512;

const ALLOWED_EXTENSIONS: &[&str] = &[
    "rs", "toml", "md", "txt", "lock", "yml", "yaml", "json", "hlsl", "hlsli", "ps1", "cmd", "sh",
    // Project-owned tooling scripts (still checked for size, NULs and embedded data).
    "py",
];
const ALLOWED_NAMES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    ".x2x-root",
    "pre-commit",
    "LICENSE",
    "NOTICE",
    "LICENSE-MIT",
    "LICENSE-APACHE",
];

/// The sole approved binary, bound to the exact owner-verified blob rather
/// than exempting every future file at the same path.
struct Exception {
    path: &'static str,
    size: usize,
    git_blob: &'static str,
    reason: &'static str,
}

const EXCEPTIONS: &[Exception] = &[
    Exception {
        path: "crates/x2x-formats/src/bcpack-tables.bin",
        size: 77_982,
        git_blob: "1e548501764588b06e2ed47aa7fed263cd797f3b",
        reason: "owner-approved BCPack tables (2026-11-29), SHA-256 \
                 1f1d4760419202bb5672f0c428ce51e456b5d08fbaec8f371d043fd94e01c36b",
    },
    // Owner decision (2026-12-02): the Xbox console-library progress map
    // uses the two datasets published by omonkeyz/xbox-emulator (GPL-3.0,
    // commit a618736df799d21d9a565d08893355fc3c96fdf5). They hold only
    // DLL/export names and import name lists, not code or assets, and are
    // committed as the same git blobs (LF-normalized by .gitattributes);
    // any edit breaks the blob check on purpose.
    Exception {
        path: "tools/progress/data/console_exports.json",
        size: 2_097_562,
        git_blob: "a1c5f2b9aeebe0a5b77157124208b27d273359d9",
        reason: "owner-approved console export-name dataset (2026-12-02), \
                 from omonkeyz/xbox-emulator a618736df799d21d9a565d08893355fc3c96fdf5",
    },
    Exception {
        path: "tools/progress/data/title_imports.json",
        size: 677_999,
        git_blob: "279fc60ccfcf09a23267fa7ae755abc71bda2e2d",
        reason: "owner-approved title import-name dataset (2026-12-02), \
                 from omonkeyz/xbox-emulator a618736df799d21d9a565d08893355fc3c96fdf5",
    },
];

/// Signatures of formats that must never be committed.
const FORBIDDEN_MAGIC: &[(&[u8], &str)] = &[
    (b"MZ", "PE executable"),
    (b"DXBC", "shader container"),
    (b"DDS ", "DDS texture"),
    (b"RIFF", "RIFF (audio/video)"),
    (b"BC\xC0\xDE", "LLVM bitcode"),
    (b"Microsoft C/C++ MSF", "PDB"),
    (b"!<arch>", "library archive"),
    (b"PK\x03\x04", "zip"),
    (b"7z\xBC\xAF", "7-zip"),
    (b"MSCF", "cabinet"),
    (b"\xD0\xCF\x11\xE0", "MSI/OLE"),
];

pub fn run(root: &Path, staged: bool) -> Result<()> {
    let files = list_files(root, staged)?;
    let mut violations = Vec::new();
    for path in &files {
        let content = if staged {
            let out = Command::new("git")
                .args(["show", &format!(":{path}")])
                .current_dir(root)
                .output()?;
            if !out.status.success() {
                continue; // deleted in the index
            }
            out.stdout
        } else {
            match std::fs::read(root.join(path)) {
                Ok(c) => c,
                Err(_) => continue,
            }
        };
        if let Some(exception) = EXCEPTIONS
            .iter()
            .find(|exception| exception.path == path.as_str())
        {
            if content.len() != exception.size {
                violations.push(format!(
                    "{path}: {} requires exactly {} bytes, got {}",
                    exception.reason,
                    exception.size,
                    content.len()
                ));
            } else if git_blob_hash(root, &content)? != exception.git_blob {
                violations.push(format!(
                    "{path}: {} does not match the approved blob",
                    exception.reason
                ));
            }
            continue;
        }
        for problem in check(path, &content) {
            violations.push(format!("{path}: {problem}"));
        }
    }
    if violations.is_empty() {
        println!("asset policy: {} files ok", files.len());
        return Ok(());
    }
    for v in &violations {
        eprintln!("POLICY: {v}");
    }
    bail!(
        "{} asset-policy violation(s). Nothing from the game may be committed; \
         see docs/asset-policy.md",
        violations.len()
    )
}

fn git_blob_hash(root: &Path, content: &[u8]) -> Result<String> {
    let mut child = Command::new("git")
        .args(["hash-object", "--stdin"])
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git hash-object")?;
    let mut stdin = child
        .stdin
        .take()
        .context("opening git hash-object stdin")?;
    let written = stdin.write_all(content);
    drop(stdin);
    let out = child
        .wait_with_output()
        .context("waiting for git hash-object")?;
    written.context("writing approved blob to git hash-object")?;
    if !out.status.success() {
        bail!(
            "git hash-object failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let hash = String::from_utf8(out.stdout).context("git hash-object returned non-UTF-8")?;
    Ok(hash.trim().to_owned())
}

pub(crate) fn list_files(root: &Path, staged: bool) -> Result<Vec<String>> {
    let git = |args: &[&str]| -> Result<Option<Vec<String>>> {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .context("running git")?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(
            out.stdout
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8_lossy(s).replace('\\', "/"))
                .collect(),
        ))
    };
    if staged {
        return git(&[
            "diff",
            "--cached",
            "--name-only",
            "--diff-filter=ACMRT",
            "-z",
        ])?
        .context("--staged needs a git repository");
    }
    if let Some(mut tracked) = git(&[
        "ls-files",
        "-z",
        "--cached",
        "--others",
        "--exclude-standard",
    ])? {
        tracked.sort();
        tracked.dedup();
        return Ok(tracked);
    }
    // Not a git repository: walk everything except build output.
    Ok(walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| !matches!(e.file_name().to_str(), Some("target" | ".git")))
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| {
            e.path()
                .strip_prefix(root)
                .ok()
                .map(|p| p.to_string_lossy().replace('\\', "/"))
        })
        .collect())
}

/// All problems with one file. Pure, for testing.
pub fn check(path: &str, content: &[u8]) -> Vec<String> {
    let mut problems = Vec::new();
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    let allowed = ALLOWED_NAMES.contains(&name)
        || ext
            .as_deref()
            .is_some_and(|e| ALLOWED_EXTENSIONS.contains(&e));
    if !allowed {
        problems.push("file type not on the allowlist".to_owned());
    }
    if content.len() >= MAX_FILE_SIZE {
        problems.push(format!(
            "{} bytes exceeds the {MAX_FILE_SIZE}-byte limit",
            content.len()
        ));
    }
    for (magic, what) in FORBIDDEN_MAGIC {
        if content.starts_with(magic) {
            problems.push(format!("looks like a {what}"));
        }
    }
    if content.contains(&0) {
        problems.push("binary content (NUL bytes)".to_owned());
    } else if let Some(run) = longest_encoded_run(content)
        && run > MAX_ENCODED_RUN
    {
        problems.push(format!("{run}-character hex/base64 run (embedded data?)"));
    } else {
        let digits = longest_hex_literal_run(content);
        if digits > MAX_ENCODED_RUN {
            problems.push(format!(
                "{digits} hex digits in one run of \\x/0x literals (embedded data?)"
            ));
        }
    }
    problems
}

/// Longest run of characters that could be hex or base64 payload. Base64url
/// uses `-` and `_`; line-wrapped payloads are accumulated when whole lines
/// consist only of encoded data.
fn longest_encoded_run(content: &[u8]) -> Option<usize> {
    let is_payload =
        |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_');
    let mut longest = content
        .split(|b| !is_payload(b))
        .map(<[u8]>::len)
        .max()
        .unwrap_or(0);

    const MIN_WRAPPED_LINE: usize = 16;
    let mut wrapped = 0;
    for line in content.split(|&b| b == b'\n') {
        let line = line.trim_ascii();
        if line.len() >= MIN_WRAPPED_LINE && line.iter().all(is_payload) {
            wrapped += line.len();
            longest = longest.max(wrapped);
        } else {
            wrapped = 0;
        }
    }
    (longest > 0).then_some(longest)
}

/// Most hex digits in `\xNN` escapes or `0x` literals with only commas,
/// whitespace or backslashes between them: a byte string or `xxd -i` array,
/// which `longest_encoded_run` sees as many 3- or 4-character runs.
///
/// shortcut: decimal arrays (`[77, 90, ...]`) still pass; add a literal count
/// if one shows up.
fn longest_hex_literal_run(content: &[u8]) -> usize {
    let (mut i, mut run, mut longest) = (0, 0, 0);
    while i < content.len() {
        match &content[i..] {
            [b'\\' | b'0', b'x' | b'X', rest @ ..] => {
                let len = rest
                    .iter()
                    .take_while(|b| b.is_ascii_hexdigit() || **b == b'_')
                    .count();
                run += rest[..len].iter().filter(|b| b.is_ascii_hexdigit()).count();
                longest = longest.max(run);
                // Skip a type suffix such as `u8` or `u32`.
                let suffix = rest[len..]
                    .iter()
                    .take_while(|b| b.is_ascii_alphanumeric())
                    .count();
                i += 2 + len + suffix;
            }
            [b, ..] if matches!(b, b',' | b'\\') || b.is_ascii_whitespace() => i += 1,
            _ => {
                run = 0;
                i += 1;
            }
        }
    }
    longest
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{MAX_FILE_SIZE, check, list_files, run};

    /// Enforces the policy wherever tests run, even in clones without the hook.
    #[test]
    fn repository_passes_policy() {
        super::run(&crate::workspace_root(), false).unwrap();
    }

    #[test]
    fn accepts_source() {
        assert!(check("crates/x/src/lib.rs", b"fn main() {}\n").is_empty());
        assert!(check(".gitignore", b"/target/\n").is_empty());
        assert!(check(".githooks/pre-commit", b"#!/bin/sh\n").is_empty());
    }

    #[test]
    fn rejects_game_like_files() {
        assert!(!check("assets/tex.dds", b"DDS \x7c\0\0\0").is_empty());
        assert!(
            !check("notes.txt", b"MZ\x90\0").is_empty(),
            "magic wins over extension"
        );
        assert!(
            !check("data.bin", b"hello").is_empty(),
            "extension not allowed"
        );
        assert!(
            !check("a.rs", &vec![b'a'; 600 * 1024]).is_empty(),
            "too big"
        );
    }

    #[test]
    fn rejects_data_smuggled_into_text() {
        let blob = format!("const DATA: &str = \"{}\";", "A1".repeat(400));
        assert!(!check("src/blob.rs", blob.as_bytes()).is_empty());
    }

    #[test]
    fn rejects_base64url_and_line_wrapped_payloads() {
        let base64url = "A-_".repeat(200);
        assert!(
            !check("src/blob.rs", base64url.as_bytes()).is_empty(),
            "base64url payload passed"
        );

        let wrapped = format!(
            "const DATA: &str = \"\n{}\n\";",
            vec!["A".repeat(76); 8].join("\n")
        );
        assert!(
            !check("src/blob.rs", wrapped.as_bytes()).is_empty(),
            "line-wrapped base64 payload passed"
        );
    }

    #[test]
    fn file_size_limit_is_exclusive() {
        let mut at_limit = Vec::with_capacity(MAX_FILE_SIZE);
        for i in 0..MAX_FILE_SIZE {
            at_limit.push(if i % 2 == 0 { b'a' } else { b'\n' });
        }
        let mut below_limit = at_limit.clone();
        below_limit.pop();
        assert!(check("src/source.rs", &below_limit).is_empty());
        assert!(
            check("src/source.rs", &at_limit)
                .iter()
                .any(|problem| problem.contains("exceeds"))
        );
    }

    #[test]
    fn bcpack_exception_only_accepts_the_approved_blob() {
        let tmp = TestDir::new();
        git(tmp.path(), &["init", "--quiet"]);
        let relative = Path::new("crates/x2x-formats/src/bcpack-tables.bin");
        let path = tmp.path().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        std::fs::write(&path, b"synthetic bytes").unwrap();
        assert!(run(tmp.path(), false).is_err(), "wrong size was exempted");

        std::fs::write(&path, vec![b'X'; 77_982]).unwrap();
        assert!(
            run(tmp.path(), false).is_err(),
            "different bytes of the approved size were exempted"
        );
    }

    #[test]
    fn staged_policy_checks_file_type_changes() {
        let tmp = TestDir::new();
        let root = tmp.path();
        git(root, &["init", "--quiet"]);
        std::fs::write(root.join("asset.rs"), b"fn main() {}\n").unwrap();
        git(root, &["add", "--", "asset.rs"]);
        git(
            root,
            &[
                "-c",
                "user.name=Policy Test",
                "-c",
                "user.email=policy@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "initial",
            ],
        );

        let target = root.join("target");
        std::fs::write(&target, "A".repeat(600)).unwrap();
        let hash = git(root, &["hash-object", "-w", "--", "target"]);
        let hash = String::from_utf8(hash).unwrap();
        let hash = hash.trim();
        git(
            root,
            &[
                "update-index",
                "--cacheinfo",
                &format!("120000,{hash},asset.rs"),
            ],
        );

        assert_eq!(list_files(root, true).unwrap(), vec!["asset.rs"]);
        assert!(run(root, true).is_err(), "type change was not inspected");
    }

    fn git(root: &Path, args: &[&str]) -> Vec<u8> {
        let out = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("x2x-xtask-policy-{}-{id}", std::process::id()));
                match std::fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("creating {}: {error}", path.display()),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Synthetic bytes, never game data.
    fn synthetic(n: u32) -> impl Iterator<Item = u32> {
        (0..n).map(|i| (i * 37 + 11) % 256)
    }

    #[test]
    fn rejects_data_smuggled_as_an_escaped_byte_string() {
        // 4096 bytes as one unbroken `\xNN` hex run, the shape a byte-string
        // literal of copied data takes.
        let esc: String = synthetic(4096).map(|b| format!("\\x{b:02x}")).collect();
        let src = format!("pub const DATA: &[u8] = b\"{esc}\";\n");
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of \\x-escaped hex passed",
            src.len()
        );
    }

    #[test]
    fn rejects_data_smuggled_as_a_hex_byte_array() {
        // `xxd -i` style: 4096 bytes as hex literals.
        let lits: Vec<String> = synthetic(4096).map(|b| format!("0x{b:02x}")).collect();
        let src = format!("pub const DATA: [u8; 4096] = [{}];\n", lits.join(", "));
        assert!(
            !check("src/data.rs", src.as_bytes()).is_empty(),
            "{} bytes of hex array passed",
            src.len()
        );
        // A short constant table, like the 16-entry ones in the tree, stays legal.
        let table: Vec<String> = synthetic(16).map(|w| format!("0x{w:08x}_u32")).collect();
        let src = format!(
            "const T: [u32; 16] = [\n    {},\n];\n",
            table.join(",\n    ")
        );
        assert!(check("src/table.rs", src.as_bytes()).is_empty());
    }
}
