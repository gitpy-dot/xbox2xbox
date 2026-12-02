//! Read-only shader container inspection.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context, Result};
use x2x_core::config::Config;
use x2x_shader::{Container, DxilProgram, FourCC, ShaderKind, XboxExtras, gfx10, native};

pub(crate) const MAX_FILE_BYTES: u64 = 2 << 30;

#[derive(Debug, PartialEq, Eq)]
pub struct ProgramInfo {
    pub kind: ShaderKind,
    pub shader_model: (u8, u8),
    pub dxil_version: u32,
    pub bitcode_bytes: usize,
    pub extras: XboxExtras,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NativeInfo {
    pub part: String,
    pub program: native::NativeProgram,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ShaderInfo {
    pub offset: usize,
    pub digest: [u8; 16],
    pub version: (u16, u16),
    pub parts: Vec<(String, usize)>,
    pub program: Option<ProgramInfo>,
    pub natives: Vec<NativeInfo>,
    pub native_errors: Vec<String>,
    /// The whole container (`offset..offset + total`), for translation.
    pub container: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Inspection {
    Found(ShaderInfo),
    Malformed(String),
}

pub fn run(paths: &[PathBuf], verbose: bool, disasm: bool) -> Result<()> {
    let configured;
    let roots: &[PathBuf] = if paths.is_empty() {
        let config = Config::load()?;
        configured = vec![config.require_game_dir()?.to_path_buf()];
        &configured
    } else {
        paths
    };
    let files = collect_files(roots)?;
    let mut found = 0usize;
    let mut malformed = 0usize;
    let mut skipped = 0usize;
    for path in files {
        let metadata = std::fs::metadata(&path)
            .with_context(|| format!("reading metadata for {}", path.display()))?;
        if metadata.len() > MAX_FILE_BYTES {
            skipped += 1;
            if verbose {
                println!(
                    "skipping large file {} ({} bytes)",
                    path.display(),
                    metadata.len()
                );
            }
            continue;
        }
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        for inspection in inspect_bytes(&bytes) {
            match inspection {
                Inspection::Found(info) => {
                    found += 1;
                    println!("{} +{:#x}", path.display(), info.offset);
                    println!("  digest: {:032x}", u128::from_le_bytes(info.digest));
                    println!("  container: {}.{}", info.version.0, info.version.1);
                    if verbose {
                        for (fourcc, size) in info.parts {
                            println!("  {fourcc}: {size} bytes");
                        }
                    }
                    if let Some(program) = info.program {
                        println!(
                            "  program: {:?}, SM {}.{}, DXIL {:#x}, {} bitcode bytes",
                            program.kind,
                            program.shader_model.0,
                            program.shader_model.1,
                            program.dxil_version,
                            program.bitcode_bytes
                        );
                        if verbose {
                            println!(
                                "  xbox extras: XDAT={}, xbop={}",
                                program.extras.xdat, program.extras.xbop
                            );
                        }
                    }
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
                        if disasm {
                            match gfx10::decode(&native.program.code) {
                                Ok(instructions) => {
                                    for instruction in instructions {
                                        println!(
                                            "      +{:#06x}: {}",
                                            instruction.offset,
                                            instruction.text(native.program.wave64)
                                        );
                                    }
                                }
                                Err(error) => println!("      disassembly error: {error}"),
                            }
                        }
                    }
                    for error in &info.native_errors {
                        println!("  native error: {error}");
                    }
                }
                Inspection::Malformed(error) => {
                    malformed += 1;
                    println!("{}: malformed DXBC candidate: {error}", path.display());
                }
            }
        }
    }
    println!("shaders: {found}, malformed candidates: {malformed}, large files skipped: {skipped}");
    Ok(())
}

pub fn inspect_bytes(data: &[u8]) -> Vec<Inspection> {
    let mut inspections = Vec::new();
    for (offset, _) in data.windows(4).enumerate() {
        if &data[offset..offset + 4] != b"DXBC" {
            continue;
        }
        match Container::parse(&data[offset..]) {
            Ok(container) => {
                let program = container
                    .part(FourCC::DXIL)
                    .or_else(|| container.part(FourCC::STAT))
                    .and_then(|part| DxilProgram::parse(part.data).ok())
                    .map(|program| ProgramInfo {
                        kind: program.kind,
                        shader_model: program.shader_model,
                        dxil_version: program.dxil_version,
                        bitcode_bytes: program.bitcode.len(),
                        extras: program.xbox_extras(),
                    });
                let mut natives = Vec::new();
                let mut native_errors = Vec::new();
                for part in &container.parts {
                    if !matches!(part.fourcc, FourCC::DXIL | FourCC::STAT | FourCC::ACCC) {
                        continue;
                    }
                    match native::native_programs(part.data) {
                        Ok(programs) => {
                            for program in programs {
                                natives.push(NativeInfo {
                                    part: part.fourcc.to_string(),
                                    program,
                                });
                            }
                        }
                        Err(error) => native_errors
                            .push(format!("{} at +{:#x}: {error}", part.fourcc, part.offset)),
                    }
                }
                let total = u32::from_le_bytes(
                    data[offset + 0x18..offset + 0x1c]
                        .try_into()
                        .expect("container header is in bounds"),
                ) as usize;
                inspections.push(Inspection::Found(ShaderInfo {
                    offset,
                    digest: container.digest,
                    version: container.version,
                    parts: container
                        .parts
                        .iter()
                        .map(|part| (part.fourcc.to_string(), part.data.len()))
                        .collect(),
                    program,
                    natives,
                    native_errors,
                    container: data[offset..offset + total].to_vec(),
                }));
            }
            Err(error) => inspections.push(Inspection::Malformed(error.to_string())),
        }
    }
    inspections
}

pub(crate) fn collect_files(roots: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut pending: Vec<PathBuf> = roots.to_vec();
    let mut files = BTreeSet::new();
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path)
            .with_context(|| format!("examining {}", path.display()))?;
        if metadata.file_type().is_symlink() {
            continue;
        }
        if metadata.is_dir() {
            let entries = std::fs::read_dir(&path)
                .with_context(|| format!("reading directory {}", path.display()))?;
            for entry in entries {
                pending.push(
                    entry
                        .with_context(|| format!("reading directory {}", path.display()))?
                        .path(),
                );
            }
        } else if metadata.is_file() {
            files.insert(path);
        }
    }
    Ok(files.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn container(parts: &[(FourCC, &[u8])]) -> Vec<u8> {
        let table = 0x20 + 4 * parts.len();
        let total = table + parts.iter().map(|(_, data)| 8 + data.len()).sum::<usize>();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"DXBC");
        out.extend_from_slice(&[0xab; 16]);
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
        let mut offset = table;
        for (_, data) in parts {
            out.extend_from_slice(&(offset as u32).to_le_bytes());
            offset += 8 + data.len();
        }
        for (fourcc, data) in parts {
            out.extend_from_slice(&fourcc.0);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
        }
        out
    }

    fn program() -> Vec<u8> {
        let bitcode = [0x42, 0x43, 0xc0, 0xde, 1, 2, 3, 4];
        let mut out = Vec::new();
        out.extend_from_slice(&((5u32 << 16) | 0x66).to_le_bytes());
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(b"DXIL");
        out.extend_from_slice(&0x106u32.to_le_bytes());
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&(bitcode.len() as u32).to_le_bytes());
        out.extend_from_slice(&bitcode);
        out
    }

    #[test]
    fn finds_embedded_containers_and_reports_dxil_metadata() {
        let shader = container(&[(FourCC::DXIL, &program()), (FourCC::HASH, &[0; 20])]);
        let mut archive = vec![9; 13];
        archive.extend_from_slice(&shader);
        archive.extend_from_slice(&shader);
        let found = inspect_bytes(&archive);
        assert_eq!(found.len(), 2);
        let Inspection::Found(info) = &found[0] else {
            panic!("expected shader");
        };
        assert_eq!(info.offset, 13);
        assert_eq!(info.digest, [0xab; 16]);
        assert_eq!(info.parts, vec![("DXIL".into(), 32), ("HASH".into(), 20)]);
        assert_eq!(
            info.program,
            Some(ProgramInfo {
                kind: ShaderKind::Compute,
                shader_model: (6, 6),
                dxil_version: 0x106,
                bitcode_bytes: 8,
                extras: XboxExtras::default(),
            })
        );
    }

    fn fspx_part() -> Vec<u8> {
        const HEADER: usize = 0x10;
        const ENTRIES: usize = 3;
        const PACKET: usize = HEADER + ENTRIES * 16;
        const PACKET_BYTES: usize = 0x1c;
        const CODE: usize = PACKET + PACKET_BYTES;
        const CODE_BYTES: usize = 4;
        const META: usize = CODE + CODE_BYTES;
        const META_BYTES: usize = 0x18;
        let total = META + META_BYTES;

        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"FSPX");
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(ENTRIES as u32).to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        for (kind, offset, size) in [
            (0u32, PACKET as u32, PACKET_BYTES as u32),
            (6, CODE as u32, CODE_BYTES as u32),
            (7, META as u32, META_BYTES as u32),
        ] {
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        out.resize(PACKET + PACKET_BYTES, 0);
        out[PACKET + 0x0c..PACKET + 0x12]
            .copy_from_slice(&[1u16, 1, 1].map(u16::to_le_bytes).concat());
        out.extend_from_slice(&0xbf81_0000u32.to_le_bytes()); // s_endpgm
        out.extend_from_slice(&0x403u32.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes()); // metadata size - 0x14
        out.extend_from_slice(&1u32.to_le_bytes()); // code dwords
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&[0x40, 0, 0, 0]);
        out
    }

    #[test]
    fn extracts_and_disassembles_native_fspx_programs() {
        let shader = container(&[(FourCC::ACCC, &fspx_part())]);
        let found = inspect_bytes(&shader);
        let Inspection::Found(info) = &found[0] else {
            panic!("expected shader");
        };
        assert_eq!(info.natives.len(), 1);
        let native = &info.natives[0];
        assert_eq!(native.part, "ACCC");
        assert_eq!(native.program.stage, native::HwStage::Cs);
        assert!(native.program.wave64);
        assert_eq!(native.program.vgprs, 4);
        assert!(info.native_errors.is_empty());
        let instructions = gfx10::decode(&native.program.code).unwrap();
        assert_eq!(instructions.len(), 1);
        assert_eq!(instructions[0].name(), Some("s_endpgm"));
        assert!(
            instructions[0]
                .text(native.program.wave64)
                .contains("s_endpgm")
        );
    }

    #[test]
    fn malformed_candidates_are_reported_without_panicking() {
        let mut bytes = b"prefixDXBC".to_vec();
        bytes.extend_from_slice(&[0xff; 32]);
        assert!(matches!(
            inspect_bytes(&bytes).as_slice(),
            [Inspection::Malformed(_)]
        ));
        assert!(inspect_bytes(b"no shader here").is_empty());
    }

    #[test]
    fn overlapping_file_roots_are_deduplicated() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let files = collect_files(&[root.to_path_buf(), root.to_path_buf()]).unwrap();
        let unique: BTreeSet<_> = files.iter().collect();
        assert_eq!(files.len(), unique.len());
        assert!(!files.is_empty());
    }
}
