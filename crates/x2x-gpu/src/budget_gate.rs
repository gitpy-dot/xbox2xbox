//! Budget-throttled background work (roadmap §Память и стриминг, item 2).
//!
//! A [`Throttle`] admits background requests (uploads and prefetches) against
//! the caller-supplied headroom: it reserves a floor for mandatory work,
//! pauses background work below a threshold, resumes only above a hysteresis
//! margin, and holds retries for a refusal window after an allocation failed.
//! Upload requests are never dropped — a caller whose request is queued keeps
//! its data and retries, mirroring the reference behavior where unserved
//! slots stay in the queue for later frames. Speculative prefetches are
//! dropped once the queue cap is reached, which bounds the bytes several
//! senders can accumulate.
//!
//! [`CopyTracker`] implements the slot-visibility rule: a slot shows a
//! texture only after the fence recorded for its copy has completed.
//!
//! The behavior follows VIctory-xmem's `victory-gpu/src/residency.rs`
//! (upload_refused/prefetch_limit; reviewed revision recorded in
//! docs/roadmap.md) and is CPU-only: no host D3D12 types are required, and
//! clocks arrive as caller-supplied milliseconds.

use std::collections::VecDeque;

/// Priority class of a piece of background GPU work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkClass {
    /// Frame-critical work: never gated, never queued.
    Mandatory,
    /// Streaming texture or buffer upload the title will wait on.
    Upload,
    /// Speculative prefetch that may be dropped under pressure.
    Prefetch,
}

impl WorkClass {
    /// Whether the class is subject to budget gating and queueing.
    #[must_use]
    pub const fn background(self) -> bool {
        !matches!(self, Self::Mandatory)
    }
}

/// One background request as accounted by the throttle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackgroundRequest {
    /// Caller-chosen identity, echoed back on service and refusal.
    pub id: u64,
    pub class: WorkClass,
    pub bytes: u64,
}

/// Outcome of a submit attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Submit {
    /// The request should be executed now by the caller.
    Served,
    /// The throttle retained the request for a later `next` call.
    Queued,
    /// The throttle dropped the request; the caller releases its data.
    Rejected,
}

/// Thresholds for one throttle. All byte values are relative to the headroom
/// the caller reports (`budget - usage` in the segment being protected).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThrottleConfig {
    /// Bytes kept free for mandatory work and in-flight submissions.
    pub reserve_bytes: u64,
    /// Pause background work while effective headroom falls below this.
    pub pause_below: u64,
    /// Resume only after effective headroom rises above this (hysteresis).
    pub resume_above: u64,
    /// Maximum bytes the queue will accumulate for background requests.
    pub max_queued_bytes: u64,
    /// How long an allocation refusal keeps background work paused, in ms.
    pub pause_ms: u64,
}

impl ThrottleConfig {
    /// The reference pause window from VIctory-xmem's residency behavior.
    pub const REFERENCE_PAUSE_MS: u64 = 500;

    /// Normalizes an impossible resume margin up to the pause threshold.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            resume_above: self.resume_above.max(self.pause_below),
            ..self
        }
    }
}

/// Whether background work may start right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Open,
    Paused,
}

/// Queue of background requests with budget admission and refusal holdoff.
#[derive(Debug)]
pub struct Throttle {
    config: ThrottleConfig,
    queue: VecDeque<BackgroundRequest>,
    queued_bytes: u64,
    paused_by_budget: bool,
    holdoff_until_ms: u64,
}

impl Throttle {
    #[must_use]
    pub fn new(config: ThrottleConfig) -> Self {
        Self {
            config: config.normalized(),
            queue: VecDeque::new(),
            queued_bytes: 0,
            paused_by_budget: false,
            holdoff_until_ms: 0,
        }
    }

    /// Effective headroom after the mandatory-work reserve.
    #[must_use]
    pub fn effective_headroom(&self, headroom: u64) -> u64 {
        headroom.saturating_sub(self.config.reserve_bytes)
    }

    /// Observes the current headroom at `now_ms` and applies hysteresis.
    /// Returns the gate state; a refusal holdoff keeps it closed until its
    /// window elapses.
    pub fn observe(&mut self, headroom: u64, now_ms: u64) -> Gate {
        if self.holdoff_until_ms != 0 && now_ms >= self.holdoff_until_ms {
            self.holdoff_until_ms = 0;
        }
        let effective = self.effective_headroom(headroom);
        if self.paused_by_budget {
            if effective > self.config.resume_above {
                self.paused_by_budget = false;
            }
        } else if effective < self.config.pause_below {
            self.paused_by_budget = true;
        }
        self.gate(effective)
    }

    /// Gate state for an effective headroom, including the holdoff.
    #[must_use]
    fn gate(&self, effective: u64) -> Gate {
        if self.paused_by_budget
            || self.holdoff_until_ms != 0
            || effective < self.config.pause_below
        {
            Gate::Paused
        } else {
            Gate::Open
        }
    }

    /// Offers a request for execution at `now_ms` given current `headroom`.
    ///
    /// Mandatory work is always served. Background work is served only while
    /// the gate is open, the queue is empty (no unfair jumping), and the
    /// request fits; otherwise it is queued, with the queue capped:
    /// prefetches beyond the cap are rejected; uploads are retained.
    pub fn submit(&mut self, request: BackgroundRequest, headroom: u64, now_ms: u64) -> Submit {
        if !request.class.background() {
            return Submit::Served;
        }
        let gate = self.observe(headroom, now_ms);
        if gate == Gate::Open
            && self.queue.is_empty()
            && self.effective_headroom(headroom) >= request.bytes
        {
            return Submit::Served;
        }
        self.enqueue(request)
    }

    /// Pops the next request to execute, or `None` while paused, held off, or
    /// short of headroom for the front request. FIFO order bounds waiting
    /// time for every sender: once the gate stays open, each queued request
    /// is reached after a finite number of earlier ones.
    pub fn next(&mut self, headroom: u64, now_ms: u64) -> Option<BackgroundRequest> {
        if self.observe(headroom, now_ms) != Gate::Open {
            return None;
        }
        let effective = self.effective_headroom(headroom);
        if self
            .queue
            .front()
            .is_none_or(|front| front.bytes > effective)
        {
            return None;
        }
        let request = self.queue.pop_front().expect("front was just inspected");
        self.queued_bytes = self.queued_bytes.saturating_sub(request.bytes);
        Some(request)
    }

    /// Reports that the host refused `request` (an allocation failed). The
    /// request goes back to the front of the queue and background work is
    /// held off for the configured pause window, so an already oversubscribed
    /// card is not probed every frame.
    pub fn refused(&mut self, request: BackgroundRequest, now_ms: u64) {
        self.holdoff_until_ms = now_ms.saturating_add(self.config.pause_ms);
        self.push_front(request);
    }

    /// Bytes currently accumulated in the queue.
    #[must_use]
    pub fn queued_bytes(&self) -> u64 {
        self.queued_bytes
    }

    /// Number of retained background requests.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    fn enqueue(&mut self, request: BackgroundRequest) -> Submit {
        while self.queued_bytes + request.bytes > self.config.max_queued_bytes
            && self
                .queue
                .iter()
                .any(|entry| entry.class == WorkClass::Prefetch)
        {
            // Evict the newest speculative prefetch first; uploads stay.
            let index = self
                .queue
                .iter()
                .rposition(|entry| entry.class == WorkClass::Prefetch)
                .expect("a prefetch entry was just found");
            self.drop_queue_index(index);
        }
        if self.queued_bytes + request.bytes > self.config.max_queued_bytes {
            if request.class == WorkClass::Prefetch {
                return Submit::Rejected;
            }
            // A needed upload must not be lost: it exceeds the cap rather
            // than being dropped, and the cap still evicts new speculation.
            self.push_back(request);
            return Submit::Queued;
        }
        self.push_back(request);
        Submit::Queued
    }

    fn push_back(&mut self, request: BackgroundRequest) {
        self.queued_bytes += request.bytes;
        self.queue.push_back(request);
    }

    fn push_front(&mut self, request: BackgroundRequest) {
        self.queued_bytes += request.bytes;
        self.queue.push_front(request);
    }

    fn drop_queue_index(&mut self, index: usize) {
        if let Some(request) = self.queue.remove(index) {
            self.queued_bytes = self.queued_bytes.saturating_sub(request.bytes);
        }
    }
}

/// Slot visibility across a copy: the slot may show the texture only after
/// the fence recorded for the copy has completed on the host queue.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CopyTracker {
    fence: Option<u64>,
}

impl CopyTracker {
    /// A slot with no copy in flight or pending.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records the completion fence of a newly submitted copy. Any earlier
    /// recorded fence is superseded: the slot hides again until this one
    /// completes, so a re-upload is never shown half-copied.
    pub fn record_copy(&mut self, fence_value: u64) {
        self.fence = Some(fence_value);
    }

    /// Whether the recorded copy (if any) has completed at `last_completed`.
    /// A slot that never recorded a copy is not visible.
    #[must_use]
    pub fn visible_at(&self, last_completed: u64) -> bool {
        self.fence.is_some_and(|fence| last_completed >= fence)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const GIB: u64 = 1 << 30;

    fn config() -> ThrottleConfig {
        ThrottleConfig {
            reserve_bytes: 512 * MIB,
            pause_below: GIB,
            resume_above: 2 * GIB,
            max_queued_bytes: 4 * GIB,
            pause_ms: ThrottleConfig::REFERENCE_PAUSE_MS,
        }
    }

    fn upload(id: u64, bytes: u64) -> BackgroundRequest {
        BackgroundRequest {
            id,
            class: WorkClass::Upload,
            bytes,
        }
    }

    fn prefetch(id: u64, bytes: u64) -> BackgroundRequest {
        BackgroundRequest {
            id,
            class: WorkClass::Prefetch,
            bytes,
        }
    }

    #[test]
    fn mandatory_work_bypasses_the_gate() {
        let mut throttle = Throttle::new(config());
        let request = BackgroundRequest {
            id: 1,
            class: WorkClass::Mandatory,
            bytes: 10 * GIB,
        };
        assert_eq!(throttle.submit(request, 0, 0), Submit::Served);
    }

    #[test]
    fn budget_changes_pause_and_resume_with_hysteresis() {
        let mut throttle = Throttle::new(config());
        // eff 2.5 GiB: open.
        assert_eq!(throttle.observe(3 * GIB, 0), Gate::Open);
        // eff 0.9 GiB: below pause_below, paused.
        assert_eq!(throttle.observe(512 * MIB + 900 * MIB, 1), Gate::Paused);
        // eff 1.3 GiB: between thresholds, still paused (hysteresis).
        assert_eq!(throttle.observe(512 * MIB + 1300 * MIB, 2), Gate::Paused);
        // eff 2.1 GiB: above resume_above, resumes.
        assert_eq!(throttle.observe(512 * MIB + 2100 * MIB, 3), Gate::Open);
    }

    #[test]
    fn submit_queues_while_paused_and_serves_after_resume() {
        let mut throttle = Throttle::new(config());
        let starved = 200 * MIB; // below the reserve: paused.
        assert_eq!(
            throttle.submit(upload(1, 100 * MIB), starved, 0),
            Submit::Queued
        );
        assert_eq!(throttle.queued(), 1);
        // Still paused during the mid band even with plenty of bytes.
        assert_eq!(
            throttle.submit(upload(2, 100 * MIB), 512 * MIB + 1300 * MIB, 10),
            Submit::Queued
        );
        // After resume, requests drain in FIFO order while they fit.
        let rich = 6 * GIB;
        assert_eq!(throttle.next(rich, 20), Some(upload(1, 100 * MIB)));
        assert_eq!(throttle.next(rich, 21), Some(upload(2, 100 * MIB)));
        assert_eq!(throttle.next(rich, 22), None);
    }

    #[test]
    fn refusal_holds_retries_and_resumes_after_the_window() {
        let mut throttle = Throttle::new(config());
        let rich = 6 * GIB;
        assert_eq!(
            throttle.submit(upload(7, 200 * MIB), rich, 1000),
            Submit::Served
        );
        // The host refused that upload at 1000 ms.
        throttle.refused(upload(7, 200 * MIB), 1000);
        // Holdoff keeps work closed until 1500 ms regardless of headroom.
        assert_eq!(throttle.observe(rich, 1200), Gate::Paused);
        assert_eq!(throttle.next(rich, 1499), None);
        assert_eq!(throttle.next(rich, 1500), Some(upload(7, 200 * MIB)));
        assert_eq!(throttle.queued(), 0);
        // Submits during the holdoff queue instead of jumping the retry.
        throttle.refused(upload(8, 100 * MIB), 2000);
        assert_eq!(
            throttle.submit(upload(9, 100 * MIB), rich, 2100),
            Submit::Queued
        );
        assert_eq!(throttle.next(rich, 2500), Some(upload(8, 100 * MIB)));
        assert_eq!(throttle.next(rich, 2501), Some(upload(9, 100 * MIB)));
    }

    #[test]
    fn queue_stops_serving_requests_that_do_not_fit() {
        let mut throttle = Throttle::new(config());
        throttle.submit(upload(1, 100 * MIB), 0, 0);
        throttle.submit(upload(2, 4 * GIB), 0, 1);
        // eff 3 GiB resumes the gate and fits the 100 MiB front request but
        // not the 4 GiB one.
        let room = 512 * MIB + 3 * GIB;
        assert_eq!(throttle.next(room, 2), Some(upload(1, 100 * MIB)));
        // The 4 GiB request waits for room that actually fits it.
        assert_eq!(throttle.next(room, 3), None);
        assert_eq!(
            throttle.next(512 * MIB + 5 * GIB, 4),
            Some(upload(2, 4 * GIB))
        );
    }

    #[test]
    fn several_senders_accumulate_under_the_cap_and_drain() {
        let mut throttle = Throttle::new(ThrottleConfig {
            max_queued_bytes: GIB,
            ..config()
        });
        // Three senders alternate uploads and speculative prefetches while
        // the gate is closed.
        for round in 0..8_u64 {
            throttle.submit(upload(round, 100 * MIB), 0, round);
            throttle.submit(prefetch(100 + round, 300 * MIB), 0, round);
        }
        // Prefetch speculation stays near the cap; uploads may exceed it.
        assert!(throttle.queued_bytes() <= 8 * 100 * MIB + 600 * MIB);
        // Every retained upload drains once the gate opens; nothing is lost.
        let mut drained = Vec::new();
        while let Some(request) = throttle.next(20 * GIB, 1000) {
            drained.push(request.id);
        }
        assert!((0..8).all(|id| drained.contains(&id)));
        assert_eq!(throttle.queued_bytes(), 0);
        assert_eq!(throttle.queued(), 0);
    }

    #[test]
    fn prefetch_beyond_the_cap_is_rejected_and_uploads_survive() {
        let mut throttle = Throttle::new(config());
        for id in 0..16 {
            throttle.submit(prefetch(id, 400 * MIB), 0, id);
        }
        assert!(throttle.queued_bytes() <= 4 * GIB);
        // A queue full of uploads rejects only further speculation.
        let mut throttle = Throttle::new(config());
        for id in 0..21 {
            assert_eq!(
                throttle.submit(upload(id, 200 * MIB), 0, id),
                Submit::Queued
            );
        }
        assert_eq!(
            throttle.submit(prefetch(999, 4 * GIB), 0, 50),
            Submit::Rejected
        );
        assert_eq!(throttle.queued(), 21);
    }

    #[test]
    fn slot_shows_texture_only_after_its_copy_fence() {
        let mut slot = CopyTracker::new();
        assert!(!slot.visible_at(u64::MAX)); // no copy recorded: hidden.
        slot.record_copy(7);
        assert!(!slot.visible_at(6));
        assert!(slot.visible_at(7));
        // A re-upload hides the slot again until the new copy completes.
        slot.record_copy(9);
        assert!(!slot.visible_at(8));
        assert!(slot.visible_at(9));
    }
}
