//! Loader callbacks which phase 2 cannot wire without changing the loader.
//!
//! A later loader integration can replace these adapters. They intentionally
//! do not claim to provide crash reporting or TLS thread notifications.

pub fn disable_thread_calls(_module: usize) -> Option<bool> {
    None
}

pub fn report_unhandled(_info: *const std::ffi::c_void) {
    eprintln!("x2x-hle: unhandled title exception (loader crash reporter not connected)");
}

pub fn note_title_output(_line: &str) {}

pub fn locate(_address: usize) -> String {
    "unknown".into()
}

pub fn log_crash(message: &str) {
    eprintln!("x2x-hle: {message}");
}
