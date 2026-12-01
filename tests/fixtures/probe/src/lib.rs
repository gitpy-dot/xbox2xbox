//! Our own synthetic title DLL for loader integration tests.
//!
//! It contains no game data. Its imports cover runtime overrides, permitted
//! host APIs, a title-shipped DLL, a delay import, and a missing import. TLS and
//! `DllMain` callbacks count lifecycle notifications, and one export performs a
//! deliberate synthetic crash in a child test process.

#![cfg_attr(windows, allow(non_snake_case))]

/// A value a test can read back to prove the probe's Rust code runs.
pub fn answer() -> u32 {
    42
}

#[cfg(windows)]
mod windows_probe {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU32, Ordering};

    const DLL_PROCESS_ATTACH: u32 = 1;
    const DLL_PROCESS_DETACH: u32 = 0;
    const DLL_THREAD_ATTACH: u32 = 2;

    #[link(name = "x2x_probe_override", kind = "raw-dylib")]
    unsafe extern "system" {
        fn X2XProbeRuntimeInitialize() -> i32;
    }

    #[link(name = "x2x_probe_missing", kind = "raw-dylib")]
    unsafe extern "system" {
        fn X2XProbeMissing(value: u64) -> u64;
    }

    #[link(name = "x2x_probe_title", kind = "raw-dylib")]
    unsafe extern "system" {
        fn X2XProbeTitleValue() -> u32;
    }

    // MSVC needs both an import library and /DELAYLOAD. Rust generates the
    // library here. On GNU the build script generates a delay-import archive.
    #[cfg_attr(
        target_env = "msvc",
        link(name = "x2x_probe_delayed", kind = "raw-dylib")
    )]
    unsafe extern "system" {
        fn X2XProbeDelayed() -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount() -> u32;
        fn GetCurrentProcessId() -> u32;
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_runtime_initialize() -> i32 {
        // SAFETY: the integration test binds this synthetic import before calling.
        unsafe { X2XProbeRuntimeInitialize() }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_tick_override() -> u32 {
        // SAFETY: the integration test binds this host import before calling.
        unsafe { GetTickCount() }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_host_pid() -> u32 {
        // SAFETY: the integration test binds this host import before calling.
        unsafe { GetCurrentProcessId() }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_title_export() -> u32 {
        // SAFETY: the integration test binds this title-DLL import before calling.
        unsafe { X2XProbeTitleValue() }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_delayed_override() -> u32 {
        // SAFETY: the integration test eagerly binds the delay-IAT slot before calling.
        unsafe { X2XProbeDelayed() }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_missing() -> u64 {
        // SAFETY: the integration test installs a generated ReturnZero stub first.
        unsafe { X2XProbeMissing(42) }
    }

    static PROCESS_ATTACHES: AtomicU32 = AtomicU32::new(0);
    static TLS_PROCESS_ATTACHES: AtomicU32 = AtomicU32::new(0);
    static TLS_THREAD_STARTS: AtomicU32 = AtomicU32::new(0);
    static MAIN_THREAD_STARTS: AtomicU32 = AtomicU32::new(0);
    static DETACHES: AtomicU32 = AtomicU32::new(0);

    // A raw TLS-section byte forces a static TLS directory on both MSVC and
    // GNU without relying on target-specific `thread_local` support.
    #[used]
    #[unsafe(link_section = ".tls$AAA")]
    static mut TLS_SENTINEL: u8 = 0;

    unsafe extern "system" fn on_thread(_: *mut c_void, reason: u32, _: *mut c_void) {
        match reason {
            DLL_PROCESS_ATTACH => TLS_PROCESS_ATTACHES.fetch_add(1, Ordering::SeqCst),
            DLL_THREAD_ATTACH => TLS_THREAD_STARTS.fetch_add(1, Ordering::SeqCst),
            _ => 0,
        };
    }

    #[used]
    #[unsafe(link_section = ".CRT$XLB")]
    static ON_THREAD: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = on_thread;

    #[unsafe(no_mangle)]
    pub extern "system" fn DllMain(_: *mut c_void, reason: u32, _: *mut c_void) -> i32 {
        match reason {
            DLL_PROCESS_ATTACH => {
                PROCESS_ATTACHES.fetch_add(1, Ordering::SeqCst);
            }
            DLL_THREAD_ATTACH => {
                MAIN_THREAD_STARTS.fetch_add(1, Ordering::SeqCst);
                // Title code calling our runtime before Rust std finishes
                // thread setup must not abort; the loader preserves host TLS.
                // SAFETY: the loader binds this host import before attach.
                unsafe { GetTickCount() };
            }
            DLL_PROCESS_DETACH => {
                DETACHES.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        1
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_process_attaches() -> u32 {
        PROCESS_ATTACHES.load(Ordering::SeqCst)
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_tls_process_attaches() -> u32 {
        // SAFETY: reading our own static keeps the linker from dropping it.
        unsafe { std::ptr::from_ref(&ON_THREAD).read_volatile() };
        TLS_PROCESS_ATTACHES.load(Ordering::SeqCst)
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_thread_starts() -> u64 {
        // SAFETY: reading our own static keeps the linker from dropping it.
        unsafe { std::ptr::from_ref(&ON_THREAD).read_volatile() };
        u64::from(TLS_THREAD_STARTS.load(Ordering::SeqCst)) << 32
            | u64::from(MAIN_THREAD_STARTS.load(Ordering::SeqCst))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn probe_detaches() -> u32 {
        DETACHES.load(Ordering::SeqCst)
    }

    /// Deliberately faults at a null write. Called only in a child process.
    ///
    /// # Safety
    /// Always raises an access violation; never call in the test runner.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn probe_crash() {
        // SAFETY: this synthetic export is called only in the crash child process.
        unsafe { std::ptr::null_mut::<u32>().write_volatile(0x1357) };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_probe_runs() {
        assert_eq!(super::answer(), 42);
    }
}
