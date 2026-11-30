//! CPU frame pacing: the title sets a frame interval and waits for each frame
//! to begin. Our clock starts with the first interval set and ticks once per
//! interval; the token is the frame number. Each event kind (origin, vblank,
//! flip) happens once per tick, so two waits for the same kind never end on
//! the same tick: the title polls the origin with "token on time-out"
//! (starting its next frame at once) and is paced by a blocking wait for the
//! flip before each present.
//!
//! SPDX-License-Identifier: GPL-3.0-or-later
//! Ported from VIctory-7900XTX's `victory-gpu::frame` (Marvisak and
//! contributors) under GPL-3.0-or-later. The clock, per-kind tick arithmetic,
//! late-event path and token rules follow that module; environment switches
//! are renamed to the `X2X_*` namespace.
//!
//! shortcut: event offsets are ignored (every event is at the tick); tie the
//! clock to presentation if a title paces by them. The reference's frame-drift
//! limitation on a single display is not fixed here either.
//!
//! `X2X_FRAME_INTERVAL_MS=<ms>` ticks at that interval whatever the title
//! sets (16.667: 60 a second; 0: no wait at all, every wait ends at once);
//! unset, the title's interval as before. `X2X_LATE_WAITS=1` sleeps to the
//! next tick even when an event has already passed, as the reference did
//! before its late-event fast path.
//!
//! Only `Instant`, `Mutex` and atomics are used, so the module is testable on
//! any host and performs no GPU work.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::object::{HResult, S_FALSE, S_OK, This};

/// What a wait returns when its time is up first.
const TIMEOUT: HResult = S_FALSE;
/// The frame-origin event: the one that starts frames and makes tokens.
const ORIGIN: u32 = 0;
/// Make the frame's token even if the wait times out (the title starts the
/// frame early).
const TOKEN_ON_TIMEOUT: u32 = 2;
const SIXTIETH: Duration = Duration::from_micros(16_667);

/// `X2X_FRAME_INTERVAL_MS`: the interval asked for in place of the title's
/// (zero: no wait). Read once.
fn asked() -> Option<Duration> {
    static ASKED: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| {
        let spec = std::env::var("X2X_FRAME_INTERVAL_MS").ok()?;
        let ms = parse_ms(&spec);
        match ms {
            Some(d) => tracing::info!(
                interval = ?d,
                "frame interval of ours in place of the title's (X2X_FRAME_INTERVAL_MS)"
            ),
            None => tracing::warn!(
                spec,
                "X2X_FRAME_INTERVAL_MS: expected milliseconds from 0 to 1000; the title's interval kept"
            ),
        }
        ms
    })
}

/// `16.667` → 16,667 us; 0 → zero; negative, more than a second or not a
/// number → `None`.
fn parse_ms(spec: &str) -> Option<Duration> {
    let ms = spec
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|ms| ms.is_finite() && (0.0..=1000.0).contains(ms))?;
    Some(Duration::from_nanos((ms * 1e6).round() as u64))
}

/// `X2X_LATE_WAITS=1`: sleep to the next tick instead of ending at once on an
/// event that has already happened. Read once.
fn late_waits() -> bool {
    static LATE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LATE.get_or_init(|| std::env::var_os("X2X_LATE_WAITS").is_some_and(|v| v == "1"))
}

struct Clock {
    start: Instant,
    interval: Duration,
    /// The tick number at `start` (ticks go on across interval changes).
    first: u64,
}

static CLOCK: Mutex<Option<Clock>> = Mutex::new(None);
static FRAME: AtomicU64 = AtomicU64::new(0);

fn clock() -> std::sync::MutexGuard<'static, Option<Clock>> {
    CLOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Device method: a frame every `length` microseconds. The period is how many
/// intervals a frame may take to reach the display (pipeline depth), not part
/// of the rate.
pub(crate) extern "system" fn set_interval(
    _: This,
    _output: This,
    length: u32,
    _period: u32,
    _flags: u32,
) -> HResult {
    let asked_by_title = match length {
        0 => SIXTIETH,
        us => Duration::from_micros(u64::from(us)),
    };
    let interval = asked().unwrap_or(asked_by_title);
    tracing::info!(?interval, title = ?asked_by_title, "frame interval");
    // A new interval starts from now, after the last tick handed out.
    let first = LAST
        .iter()
        .map(|t| t.load(Ordering::Relaxed))
        .max()
        .unwrap_or(0);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first,
    });
    S_OK
}

/// Device method: events are scheduled at every tick. Offsets are ignored
/// (the reference's shortcut): every event happens at the tick.
pub(crate) extern "system" fn schedule(
    _: This,
    _kind: u32,
    _offset: u32,
    _list: *const u8,
    _flags: u32,
) -> HResult {
    S_OK
}

/// Per event kind (origin, vblank, flip and later kinds): the last tick a
/// wait for it ended on.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn last(kind: u32) -> &'static AtomicU64 {
    &LAST[(kind as usize).min(LAST.len() - 1)]
}

/// The next tick after now and after the last one a wait for `kind` ended on
/// (an event happens once per tick: a wait woken a little early must not let
/// the next one end on the same tick), and how long until it.
fn next_tick(kind: u32) -> (u64, Duration) {
    let mut clock = clock();
    let c = clock.get_or_insert_with(|| Clock {
        start: Instant::now(),
        interval: asked().unwrap_or(SIXTIETH),
        first: 0,
    });
    if c.interval.is_zero() {
        // No wait: every wait ends at once, on a tick of its own.
        let tick = last(kind).load(Ordering::Relaxed) + 1;
        return (tick, Duration::ZERO);
    }
    let elapsed = c.start.elapsed().as_nanos();
    let interval = c.interval.as_nanos().max(1);
    let tick =
        (c.first + (elapsed / interval + 1) as u64).max(last(kind).load(Ordering::Relaxed) + 1);
    let at = u128::from(tick - c.first) * interval;
    (
        tick,
        Duration::from_nanos(at.saturating_sub(elapsed) as u64),
    )
}

/// Device method: blocks until the next tick (or the time-out); an origin
/// wait then hands out the new frame's token. Other events keep the token the
/// title passes. Ticks are absolute (start plus whole intervals), so lateness
/// never accumulates.
pub(crate) extern "system" fn wait(
    _: This,
    kind: u32,
    timeout_ms: u32,
    _list: *const u8,
    flags: u32,
    token: *mut u64,
) -> HResult {
    let origin = kind == ORIGIN;
    let (mut tick, mut wait) = next_tick(kind);
    let limit = Duration::from_millis(u64::from(timeout_ms));
    // A blocking wait for an event that has happened since the last wait for
    // it ended (a frame took longer than a tick) ends at once, on the tick
    // that passed: sleeping on to the next one cost 17 ms of every 730 ms
    // frame in the reference's run 58. Polls (a time-out shorter than a tick)
    // answer as before. `X2X_LATE_WAITS=1` sleeps to the next tick instead.
    if !late_waits() && limit >= wait && tick > last(kind).load(Ordering::Relaxed) + 1 {
        tick -= 1;
        wait = Duration::ZERO;
    }
    let hr = if wait > limit {
        std::thread::sleep(limit);
        TIMEOUT
    } else {
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
        last(kind).fetch_max(tick, Ordering::Relaxed);
        S_OK
    };
    // A frame begun on a time-out takes no tick: its flip still does.
    if origin && (hr == S_OK || flags & TOKEN_ON_TIMEOUT != 0) {
        // Tokens count frames (consecutive), not ticks.
        let frame = FRAME.fetch_add(1, Ordering::Relaxed) + 1;
        if !token.is_null() {
            // SAFETY: checked non-null; the title passes its token.
            unsafe { token.write(frame) };
        }
    }
    tracing::debug!(
        kind,
        timeout_ms,
        flags,
        hr,
        tick,
        wait_us = wait.as_micros() as u64,
        "frame wait"
    );
    hr
}

/// Device method: no statistics are kept, so none are returned.
///
/// The reference's output contract is exactly this: write zero to the caller's
/// entry `count` and leave the entry buffer untouched. It has no statistics
/// struct at all, so there is no field order or size to reproduce; CPU-only
/// operation cannot fill GPU timing fields. The only write is the caller's
/// `count` (a `u32`), bounded by that parameter.
pub(crate) extern "system" fn statistics(
    _: This,
    _token: u64,
    _kinds: u32,
    count: *mut u32,
    _out: *mut u8,
) -> HResult {
    if !count.is_null() {
        // SAFETY: checked non-null; the title supplies room for one `u32`.
        unsafe { count.write(0) };
    }
    S_OK
}

/// Serializes tests that own the process-wide clock.
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Replaces the clock and per-kind ticks with a known interval, so a test
/// never depends on the process environment or on wall-clock history.
#[cfg(test)]
pub(crate) fn reset_for_tests(interval: Duration) {
    for tick in &LAST {
        tick.store(0, Ordering::Relaxed);
    }
    FRAME.store(0, Ordering::Relaxed);
    *clock() = Some(Clock {
        start: Instant::now(),
        interval,
        first: 0,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_reads_milliseconds() {
        assert_eq!(parse_ms("16.667"), Some(Duration::from_micros(16_667)));
        assert_eq!(parse_ms(" 8.333 "), Some(Duration::from_micros(8_333)));
        assert_eq!(parse_ms("0"), Some(Duration::ZERO));
        assert_eq!(parse_ms("-1"), None);
        assert_eq!(parse_ms("1001"), None);
        assert_eq!(parse_ms("NaN"), None);
        assert_eq!(parse_ms("fast"), None);
    }

    #[test]
    fn waits_end_on_ticks_and_count_frames() {
        let _guard = test_guard();
        let this: This = std::ptr::null();
        let list: *const u8 = std::ptr::null();
        assert_eq!(set_interval(this, this, 0, 1, 0), S_OK);
        assert_eq!(set_interval(this, this, 2_000, 1, 0), S_OK);
        // The environment may override the title's interval; tests own the
        // clock instead of depending on it.
        reset_for_tests(Duration::from_millis(2));

        let mut first = 0;
        assert_eq!(wait(this, 0, 1_000, list, 0, &mut first), S_OK);
        let mut second = 0;
        assert_eq!(wait(this, 0, 1_000, list, 0, &mut second), S_OK);
        assert!(second > first);
        assert_eq!(wait(this, 0, 0, list, 0, &mut second), TIMEOUT);

        // Tokens count frames, a frame started early on a time-out too.
        let mut early = 0;
        assert_eq!(
            wait(this, 0, 0, list, TOKEN_ON_TIMEOUT, &mut early),
            TIMEOUT
        );
        let mut early_again = 0;
        assert_eq!(
            wait(this, 0, 0, list, TOKEN_ON_TIMEOUT, &mut early_again),
            TIMEOUT
        );
        assert!(early_again > early);
        let mut next = 0;
        assert_eq!(wait(this, 0, 1_000, list, 0, &mut next), S_OK);
        assert!(
            early == second + 1 && early_again == early + 1 && next == early_again + 1,
            "{first} {second} {early} {early_again} {next}"
        );

        // Other event kinds keep the caller's token and take their own tick.
        let mut token = 0xdead_beef_u64;
        assert_eq!(wait(this, 1, 0, list, 0, &mut token), TIMEOUT);
        assert_eq!(token, 0xdead_beef);
        assert_eq!(wait(this, 1, 1_000, list, 0, &mut token), S_OK);
        assert_eq!(token, 0xdead_beef);
        let vblank = LAST[1].load(Ordering::Relaxed);
        assert_eq!(wait(this, 1, 1_000, list, 0, &mut token), S_OK);
        assert!(LAST[1].load(Ordering::Relaxed) > vblank);
        assert_eq!(token, 0xdead_beef);

        // Two waits for the same kind never end on the same tick.
        let (tick, _) = next_tick(1);
        assert!(tick > vblank);

        // Scheduling events is accepted; offsets are ignored.
        assert_eq!(schedule(this, 1, 4_000, list, 0), S_OK);
    }

    #[test]
    fn statistics_reports_no_entries_and_keeps_the_callers_buffer() {
        let _guard = test_guard();
        let mut count = 7_u32;
        let mut out = [0xa5_u8; 16];
        assert_eq!(
            statistics(std::ptr::null(), 0, 0, &mut count, out.as_mut_ptr()),
            S_OK
        );
        assert_eq!(count, 0);
        assert_eq!(out, [0xa5; 16]);
        assert_eq!(
            statistics(
                std::ptr::null(),
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut()
            ),
            S_OK
        );
    }
}
