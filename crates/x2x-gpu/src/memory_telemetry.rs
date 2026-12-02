//! Per-category memory accounting for run diagnostics (roadmap §Память и
//! стриминг, item 1).
//!
//! The ledger is pure atomic state: allocation sites charge and release bytes,
//! and every category keeps its high-water mark. A probe combines the ledger
//! with the live DXGI budget, the process commit charge, and per-queue retained
//! bytes into one log line, so a peak can be attributed to the category that
//! grew and the queue that held memory. The accounting is CPU-testable without
//! hardware; the budget and commit columns only exist on Windows.
//!
//! `X2X_MEMORY_TELEMETRY=<seconds>` makes the host backend log one probe at
//! most every that many seconds, checked at command-list submissions. Without
//! the variable, only explicit [`MemoryTelemetry::log_probe`] calls emit.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Number of accounted categories.
pub const CATEGORY_COUNT: usize = 6;

/// Category of a host-side memory charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryCategory {
    /// Bytes of explicit host heaps (`ID3D12Heap` total size).
    Heaps,
    /// Bytes actually occupied by placed resources inside those heaps.
    PlacedInHeaps,
    /// Bytes of committed resources that are not upload/readback staging.
    Committed,
    /// Upload and readback staging bytes.
    Staging,
    /// Shadow copies of title memory kept for change tracking.
    Shadow,
    /// Bytes released by the CPU but still held by unfinished GPU work.
    PendingRelease,
}

pub const CATEGORIES: [MemoryCategory; CATEGORY_COUNT] = [
    MemoryCategory::Heaps,
    MemoryCategory::PlacedInHeaps,
    MemoryCategory::Committed,
    MemoryCategory::Staging,
    MemoryCategory::Shadow,
    MemoryCategory::PendingRelease,
];

impl MemoryCategory {
    /// Stable name used as the log field.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Heaps => "heaps",
            Self::PlacedInHeaps => "placed_in_heaps",
            Self::Committed => "committed",
            Self::Staging => "staging",
            Self::Shadow => "shadow",
            Self::PendingRelease => "pending_release",
        }
    }
}

/// Host command queue kinds for retained-memory attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueKind {
    Graphics,
    Compute,
    Copy,
}

pub const QUEUE_KINDS: [QueueKind; 3] = [QueueKind::Graphics, QueueKind::Compute, QueueKind::Copy];

impl QueueKind {
    /// Stable name used as the log field.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Graphics => "graphics",
            Self::Compute => "compute",
            Self::Copy => "copy",
        }
    }

    #[must_use]
    pub fn index(self) -> usize {
        QUEUE_KINDS
            .iter()
            .position(|&candidate| candidate == self)
            .expect("every queue kind is in QUEUE_KINDS")
    }

    fn from_index(index: usize) -> Self {
        QUEUE_KINDS[index]
    }
}

#[cfg(windows)]
impl QueueKind {
    /// Maps a host command list type to an accounted queue kind. Direct and
    /// the video/decode types all share the graphics account.
    #[must_use]
    pub fn from_list_type(
        list_type: windows::Win32::Graphics::Direct3D12::D3D12_COMMAND_LIST_TYPE,
    ) -> Self {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY,
        };
        if list_type == D3D12_COMMAND_LIST_TYPE_COMPUTE {
            Self::Compute
        } else if list_type == D3D12_COMMAND_LIST_TYPE_COPY {
            Self::Copy
        } else {
            Self::Graphics
        }
    }
}

fn category_index(category: MemoryCategory) -> usize {
    CATEGORIES
        .iter()
        .position(|&candidate| candidate == category)
        .expect("every category is in CATEGORIES")
}

/// Bytes charged per category plus high-water marks.
#[derive(Debug, Default)]
pub struct MemoryLedger {
    bytes: [AtomicU64; CATEGORY_COUNT],
    peaks: [AtomicU64; CATEGORY_COUNT],
}

impl MemoryLedger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Accounts `bytes` newly held in `category`.
    pub fn charge(&self, category: MemoryCategory, bytes: u64) {
        let index = category_index(category);
        let now = self.bytes[index].fetch_add(bytes, Ordering::Relaxed) + bytes;
        self.peaks[index].fetch_max(now, Ordering::Relaxed);
    }

    /// Removes `bytes` previously charged to `category`. Saturating, so a
    /// double release cannot wrap the account.
    pub fn release(&self, category: MemoryCategory, bytes: u64) {
        let index = category_index(category);
        loop {
            let current = self.bytes[index].load(Ordering::Relaxed);
            let next = current.saturating_sub(bytes);
            if self.bytes[index]
                .compare_exchange(current, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }
    }

    #[must_use]
    pub fn bytes(&self, category: MemoryCategory) -> u64 {
        self.bytes[category_index(category)].load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn peak(&self, category: MemoryCategory) -> u64 {
        self.peaks[category_index(category)].load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn snapshot(&self) -> LedgerSnapshot {
        LedgerSnapshot {
            bytes: core::array::from_fn(|index| self.bytes[index].load(Ordering::Relaxed)),
        }
    }
}

/// Category byte totals at one instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LedgerSnapshot {
    bytes: [u64; CATEGORY_COUNT],
}

impl LedgerSnapshot {
    #[must_use]
    pub fn bytes(&self, category: MemoryCategory) -> u64 {
        self.bytes[category_index(category)]
    }
}

/// Bytes retained per queue kind: work submitted but not yet proven complete.
#[derive(Debug, Default)]
pub struct QueueLedger {
    bytes: [AtomicU64; 3],
}

impl QueueLedger {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn retain(&self, kind: QueueKind, bytes: u64) {
        self.bytes[kind.index()].fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn release(&self, kind: QueueKind, bytes: u64) {
        let index = kind.index();
        loop {
            let current = self.bytes[index].load(Ordering::Relaxed);
            let next = current.saturating_sub(bytes);
            if self.bytes[index]
                .compare_exchange(current, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }
    }

    #[must_use]
    pub fn bytes(&self, kind: QueueKind) -> u64 {
        self.bytes[kind.index()].load(Ordering::Relaxed)
    }
}

/// What one probe found, independent of any logger.
#[derive(Debug, Clone, Copy)]
pub struct ProbeReport {
    /// Bytes before and at this probe.
    pub categories: [LedgerSnapshot; 2],
    /// Category whose bytes grew the most since the previous probe.
    pub growing: Option<(MemoryCategory, i64)>,
    /// Queue kind holding the most bytes now.
    pub top_queue: Option<(QueueKind, u64)>,
    pub queue_bytes: [u64; 3],
}

/// Shared telemetry state for one host device.
#[derive(Debug)]
pub struct MemoryTelemetry {
    pub ledger: MemoryLedger,
    pub queues: QueueLedger,
    previous: Mutex<Option<LedgerSnapshot>>,
    cadence: Option<std::time::Duration>,
    last_probe: AtomicU64,
}

impl Default for MemoryTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryTelemetry {
    /// Builds telemetry with the cadence from `X2X_MEMORY_TELEMETRY=<seconds>`.
    #[must_use]
    pub fn from_env() -> Self {
        let cadence = std::env::var("X2X_MEMORY_TELEMETRY")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| *seconds > 0)
            .map(std::time::Duration::from_secs);
        Self {
            ledger: MemoryLedger::new(),
            queues: QueueLedger::new(),
            previous: Mutex::new(None),
            cadence,
            last_probe: AtomicU64::new(0),
        }
    }

    /// Telemetry without an automatic probe cadence.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ledger: MemoryLedger::new(),
            queues: QueueLedger::new(),
            previous: Mutex::new(None),
            cadence: None,
            last_probe: AtomicU64::new(0),
        }
    }

    /// Cadence requested by the environment, if any.
    #[must_use]
    pub const fn cadence(&self) -> Option<std::time::Duration> {
        self.cadence
    }

    /// Compares two snapshots: the biggest category growth and the queue
    /// holding the most bytes.
    #[must_use]
    pub fn summarize(
        previous: Option<LedgerSnapshot>,
        current: &LedgerSnapshot,
        queues: &QueueLedger,
    ) -> ProbeReport {
        let baseline = previous.unwrap_or(LedgerSnapshot {
            bytes: [0; CATEGORY_COUNT],
        });
        let growing = CATEGORIES
            .iter()
            .map(|&category| {
                let delta = current.bytes(category) as i64 - baseline.bytes(category) as i64;
                (category, delta)
            })
            .filter(|&(_, delta)| delta > 0)
            .max_by_key(|&(_, delta)| delta);
        let queue_bytes = core::array::from_fn(|index| queues.bytes(QueueKind::from_index(index)));
        let top_queue = QUEUE_KINDS
            .iter()
            .map(|&kind| (kind, queue_bytes[kind.index()]))
            .filter(|&(_, bytes)| bytes > 0)
            .max_by_key(|&(_, bytes)| bytes);
        ProbeReport {
            categories: [baseline, *current],
            growing,
            top_queue,
            queue_bytes,
        }
    }

    #[cfg(windows)]
    fn log_line(&self, phase: &str, budget: &Option<crate::host::VideoMemoryBudget>) {
        let current = self.ledger.snapshot();
        let categories = CATEGORIES.iter().fold(String::new(), |mut out, &category| {
            use std::fmt::Write as _;
            let _ = write!(
                out,
                " {}={}/{}",
                category.name(),
                current.bytes(category),
                self.ledger.peak(category),
            );
            out
        });
        let queues = QUEUE_KINDS.iter().fold(String::new(), |mut out, &kind| {
            use std::fmt::Write as _;
            let _ = write!(out, " {}={}", kind.name(), self.queues.bytes(kind));
            out
        });
        let budget_text = budget.map_or_else(
            || "-".to_string(),
            |budget| {
                format!(
                    "local={}/{} non_local={}/{}",
                    budget.local.usage_bytes,
                    budget.local.budget_bytes,
                    budget.non_local.usage_bytes,
                    budget.non_local.budget_bytes,
                )
            },
        );
        let commit_text = ProcessCommit::query().map_or_else(
            || "-".to_string(),
            |commit| format!("{}/{}", commit.commit_bytes, commit.commit_limit),
        );
        tracing::info!(
            target: "x2x::memory",
            phase,
            categories = %categories,
            queues = %queues,
            video_budget = %budget_text,
            private_over_commit_limit = %commit_text,
            "memory probe"
        );
    }

    /// Logs one probe line for `phase`, remembering the snapshot for the next
    /// growth comparison. The budget callback is evaluated on every probe.
    #[cfg(windows)]
    pub fn log_probe(
        &self,
        phase: &str,
        budget: impl FnOnce() -> Option<crate::host::VideoMemoryBudget>,
    ) -> ProbeReport {
        let budget = budget();
        let current = self.ledger.snapshot();
        let mut previous = self
            .previous
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let report = Self::summarize(*previous, &current, &self.queues);
        *previous = Some(current);
        drop(previous);
        self.log_line(phase, &budget);
        report
    }

    /// Logs a probe only when the environment cadence has elapsed. Returns
    /// `None` when no cadence is configured or the probe was skipped, so the
    /// budget callback runs only on real probes.
    #[cfg(windows)]
    pub fn log_probe_if_due(
        &self,
        phase: &str,
        budget: impl FnOnce() -> Option<crate::host::VideoMemoryBudget>,
    ) -> Option<ProbeReport> {
        let cadence = self.cadence?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let last = self.last_probe.load(Ordering::Relaxed);
        if last != 0 && now.saturating_sub(last) < cadence.as_secs() {
            return None;
        }
        self.last_probe.store(now, Ordering::Relaxed);
        Some(self.log_probe(phase, budget))
    }
}

/// A budget provider probes can call without holding a device reference.
/// Queries run only when a probe actually logs.
#[cfg(windows)]
pub type BudgetQuery =
    Box<dyn Fn() -> Option<crate::host::VideoMemoryBudget> + Send + Sync + 'static>;

/// Process commit charge read from the Windows memory manager.
#[cfg(windows)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessCommit {
    /// Bytes this process has committed (pagefile charge), not just its
    /// resident working set.
    pub commit_bytes: u64,
    /// System-wide commit ceiling, in bytes; zero when unreadable.
    pub commit_limit: u64,
}

#[cfg(windows)]
impl ProcessCommit {
    /// Queries this process's commit charge. Returns `None` when the OS call
    /// fails; telemetry never treats that as fatal.
    #[must_use]
    pub fn query() -> Option<Self> {
        use std::mem::size_of;

        use windows::Win32::System::ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        use windows::Win32::System::Threading::GetCurrentProcess;

        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // SAFETY: the pseudo-handle is always valid for this process and the
        // structure pointer/size pair is consistent.
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut counters,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
            .ok()?;
        }
        let mut status = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: `dwLength` is set and the structure is writable.
        let limit_readable = unsafe { GlobalMemoryStatusEx(&mut status) }.is_ok();
        Some(Self {
            commit_bytes: counters.PagefileUsage as u64,
            commit_limit: if limit_readable {
                status.ullTotalPageFile
            } else {
                0
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_tracks_bytes_and_peaks_per_category() {
        let ledger = MemoryLedger::new();
        ledger.charge(MemoryCategory::Heaps, 100);
        ledger.charge(MemoryCategory::Staging, 30);
        ledger.charge(MemoryCategory::Heaps, 60);
        assert_eq!(ledger.bytes(MemoryCategory::Heaps), 160);
        assert_eq!(ledger.peak(MemoryCategory::Heaps), 160);
        assert_eq!(ledger.peak(MemoryCategory::Staging), 30);
        ledger.release(MemoryCategory::Heaps, 160);
        assert_eq!(ledger.bytes(MemoryCategory::Heaps), 0);
        assert_eq!(ledger.peak(MemoryCategory::Heaps), 160);
        assert_eq!(ledger.bytes(MemoryCategory::Committed), 0);
    }

    #[test]
    fn over_release_saturates_instead_of_wrapping() {
        let ledger = MemoryLedger::new();
        ledger.charge(MemoryCategory::Shadow, 10);
        ledger.release(MemoryCategory::Shadow, 40);
        assert_eq!(ledger.bytes(MemoryCategory::Shadow), 0);
        let queues = QueueLedger::new();
        queues.retain(QueueKind::Copy, 5);
        queues.release(QueueKind::Copy, 9);
        queues.release(QueueKind::Graphics, 4);
        assert_eq!(queues.bytes(QueueKind::Copy), 0);
        assert_eq!(queues.bytes(QueueKind::Graphics), 0);
    }

    #[test]
    fn summary_names_the_growing_category_and_holding_queue() {
        let ledger = MemoryLedger::new();
        ledger.charge(MemoryCategory::Staging, 5);
        ledger.charge(MemoryCategory::Committed, 7);
        let first = ledger.snapshot();
        ledger.charge(MemoryCategory::Staging, 50);
        ledger.charge(MemoryCategory::Committed, 10);
        let queues = QueueLedger::new();
        queues.retain(QueueKind::Copy, 1000);
        queues.retain(QueueKind::Graphics, 400);
        let report = MemoryTelemetry::summarize(Some(first), &ledger.snapshot(), &queues);
        assert_eq!(report.growing, Some((MemoryCategory::Staging, 50)));
        assert_eq!(report.top_queue, Some((QueueKind::Copy, 1000)));
        queues.release(QueueKind::Copy, 1000);
        let report = MemoryTelemetry::summarize(Some(first), &ledger.snapshot(), &queues);
        assert_eq!(report.top_queue, Some((QueueKind::Graphics, 400)));
    }

    #[cfg(windows)]
    #[test]
    fn first_probe_growth_is_measured_from_zero() {
        let telemetry = MemoryTelemetry::new();
        telemetry.ledger.charge(MemoryCategory::PendingRelease, 12);
        let report = telemetry.log_probe("start", || None);
        assert_eq!(report.growing, Some((MemoryCategory::PendingRelease, 12)));
        let report = telemetry.log_probe("start", || None);
        assert_eq!(report.growing, None);
        // Without an environment cadence, automatic probes stay silent.
        assert!(telemetry.log_probe_if_due("tick", || None).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn queue_kind_maps_host_list_types() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_COPY,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
        };
        assert_eq!(
            QueueKind::from_list_type(D3D12_COMMAND_LIST_TYPE_DIRECT),
            QueueKind::Graphics
        );
        assert_eq!(
            QueueKind::from_list_type(D3D12_COMMAND_LIST_TYPE_COMPUTE),
            QueueKind::Compute
        );
        assert_eq!(
            QueueKind::from_list_type(D3D12_COMMAND_LIST_TYPE_COPY),
            QueueKind::Copy
        );
    }

    #[cfg(windows)]
    #[test]
    fn process_commit_query_reports_nonzero_charge() {
        let commit = ProcessCommit::query().expect("current process commit is readable");
        assert!(commit.commit_bytes > 0);
        assert!(commit.commit_limit == 0 || commit.commit_limit >= commit.commit_bytes);
    }
}
