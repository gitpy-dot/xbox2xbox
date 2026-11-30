//! CPU-only replay of the synthetic recording format owned by `x2x-title`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use crate::synthetic_replay::Recording;

const RECORDING_FILE: &str = "frame.x2xr";

/// Decodes and replays `folder/frame.x2xr` without a GPU or title process.
pub fn run(folder: PathBuf, loops: usize) -> Result<()> {
    ensure!(loops > 0, "replay loop count must be greater than zero");
    let path = folder.join(RECORDING_FILE);
    let bytes = std::fs::read(&path)
        .with_context(|| format!("reading synthetic replay {}", path.display()))?;
    let recording = Recording::decode(&bytes)
        .with_context(|| format!("decoding synthetic replay {}", path.display()))?;

    println!("backend: x2x-title synthetic CPU replay (not D3D12/GPU replay)");
    println!("recording: {}", path.display());
    println!("commands: {}", recording.commands().len());
    println!("memory: {} bytes", recording.initial_memory().len());
    println!("loops: {loops}");

    for index in 1..=loops {
        let actual = recording
            .replay()
            .with_context(|| format!("replaying {} on loop {index}", path.display()))?;
        println!("loop {index}: byte-for-byte match ({} bytes)", actual.len());
    }
    Ok(())
}

/// Returns the canonical recording path used by [`run`].
pub fn recording_path(folder: &Path) -> PathBuf {
    folder.join(RECORDING_FILE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::synthetic_replay::{Command, Frame};

    #[test]
    fn canonical_recording_path_is_stable() {
        assert_eq!(
            recording_path(Path::new("capture")),
            PathBuf::from("capture").join("frame.x2xr")
        );
    }

    #[test]
    fn zero_loops_are_rejected_before_reading_a_recording() {
        let error = run(PathBuf::from("missing-capture"), 0).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("loop count must be greater than zero")
        );
    }

    #[test]
    fn synthetic_round_trip_uses_every_command_kind() {
        let mut frame = Frame::new(vec![0; 16]);
        frame.push(Command::Fill {
            target: 1..5,
            value: 0xa5,
        });
        frame.push(Command::Copy {
            source: 0..4,
            destination: 2,
        });
        frame.push(Command::Xor {
            target: 4..8,
            mask: 0x5a,
        });
        let encoded = frame.record().unwrap().encode();
        let decoded = Recording::decode(&encoded).unwrap();
        assert_eq!(decoded.replay().unwrap(), decoded.final_memory());
        assert_eq!(decoded.encode(), encoded);
    }
}
