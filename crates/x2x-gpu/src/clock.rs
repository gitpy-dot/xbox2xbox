//! The GPU time base the console queues report.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! The time base mirrors VIctory-7900XTX's `victory-gpu::queue`
//! (`Written::GpuTimestamp`, Marvisak and contributors, GPL-3.0-or-later).
//! Our GPU work runs on the CPU's timeline, so the GPU counter is derived
//! from the process clock (docs/shortcuts.md).

use std::sync::OnceLock;
use std::time::Instant;

/// Ticks per second of GPU timestamps and clock calibration.
pub(crate) const FREQUENCY: u64 = 100_000_000;

/// The GPU counter: [`FREQUENCY`] ticks per second since the process started.
pub(crate) fn gpu_ticks() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let elapsed = START.get_or_init(Instant::now).elapsed();
    (elapsed.as_nanos() / (1_000_000_000 / u128::from(FREQUENCY))) as u64
}

/// The CPU performance counter, the value a system timestamp carries.
pub(crate) fn cpu_ticks() -> u64 {
    #[cfg(windows)]
    {
        let mut count = 0;
        // SAFETY: a valid out pointer.
        let _ = unsafe { windows::Win32::System::Performance::QueryPerformanceCounter(&mut count) };
        count as u64
    }
    #[cfg(not(windows))]
    {
        static START: OnceLock<Instant> = OnceLock::new();
        (START.get_or_init(Instant::now).elapsed().as_nanos() / 100) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_is_the_hundred_megahertz_clock() {
        assert_eq!(FREQUENCY, 100_000_000);
    }

    #[test]
    fn both_counters_move_forward_on_the_cpu_timeline() {
        let (gpu, cpu) = (gpu_ticks(), cpu_ticks());
        std::thread::sleep(std::time::Duration::from_millis(2));
        let (later_gpu, later_cpu) = (gpu_ticks(), cpu_ticks());
        assert!(later_gpu > gpu, "gpu {gpu} -> {later_gpu}");
        assert!(later_cpu > cpu, "cpu {cpu} -> {later_cpu}");
        // 2 ms at 100 MHz is 200 000 ticks; leave room for timer slack.
        assert!(
            later_gpu - gpu >= 50_000,
            "gpu advanced only {}",
            later_gpu - gpu
        );
    }
}
