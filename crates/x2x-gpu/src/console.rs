//! Xbox Series console memory and compute models.
//!
//! Values follow VIctory-7900XTX's `victory-gpu::console` (GPL-3.0-or-later).
//! Series S's published standard-memory value is an observed compatibility
//! value, not a claim about an unpublished hardware revision.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{GpuError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    SeriesX,
    SeriesS,
}

impl Console {
    pub const ALL: [Self; 2] = [Self::SeriesX, Self::SeriesS];

    pub const fn name(self) -> &'static str {
        match self {
            Self::SeriesX => "Series X",
            Self::SeriesS => "Series S",
        }
    }

    pub const fn gpu_optimal_memory(self) -> u64 {
        match self {
            Self::SeriesX => 10 * 1024 * 1024 * 1024,
            Self::SeriesS => 0,
        }
    }

    pub const fn standard_memory(self) -> u64 {
        match self {
            Self::SeriesX => 7 * (1 << 30) / 2,
            Self::SeriesS => 7776 * 1024 * 1024,
        }
    }

    pub const fn compute_units(self) -> u32 {
        match self {
            Self::SeriesX => 52,
            Self::SeriesS => 20,
        }
    }

    /// The title's memory split as the adapter reports it: GPU-optimal and
    /// standard (bytes).
    pub const fn title_memory(self) -> (usize, usize) {
        (
            self.gpu_optimal_memory() as usize,
            self.standard_memory() as usize,
        )
    }

    pub fn parse(text: &str) -> Result<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "series-x" | "seriesx" | "x" => Ok(Self::SeriesX),
            "series-s" | "seriess" | "s" => Ok(Self::SeriesS),
            _ => Err(GpuError::InvalidArgument("unknown console model")),
        }
    }
}

static SERIES_S: AtomicBool = AtomicBool::new(false);

/// Selects the console model before the title starts. The CLI calls this from
/// `run --console`.
pub fn set(console: Console) {
    SERIES_S.store(console == Console::SeriesS, Ordering::Relaxed);
}

/// The model the platform presents: Series X unless the caller selected
/// Series S.
pub fn current() -> Console {
    if SERIES_S.load(Ordering::Relaxed) {
        Console::SeriesS
    } else {
        Console::SeriesX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_and_compute_values_match_the_console_contract() {
        assert_eq!(
            Console::SeriesX.gpu_optimal_memory(),
            10 * 1024 * 1024 * 1024
        );
        // VIctory-7900XTX's advanced configuration exposes 3.5 GiB as standard.
        assert_eq!(Console::SeriesX.standard_memory(), 7 * (1 << 30) / 2);
        assert_eq!(Console::SeriesS.gpu_optimal_memory(), 0);
        assert_eq!(Console::SeriesS.standard_memory(), 7776 * 1024 * 1024);
        assert_eq!(
            (
                Console::SeriesX.compute_units(),
                Console::SeriesS.compute_units()
            ),
            (52, 20)
        );
    }

    #[test]
    fn model_names_parse_without_guessing() {
        assert_eq!(Console::parse(" Series-X "), Ok(Console::SeriesX));
        assert_eq!(Console::parse("series-s"), Ok(Console::SeriesS));
        assert!(Console::parse("series-unknown").is_err());
    }

    #[test]
    fn title_memory_reports_the_gpu_optimal_and_standard_split() {
        assert_eq!(
            Console::SeriesX.title_memory(),
            (10 * 1024 * 1024 * 1024, 7 * (1 << 30) / 2)
        );
        assert_eq!(Console::SeriesS.title_memory(), (0, 7776 * 1024 * 1024));
    }

    #[test]
    fn the_default_model_is_series_x() {
        // No test mutates the process-wide selection, so the default holds.
        assert_eq!(current(), Console::SeriesX);
    }
}
