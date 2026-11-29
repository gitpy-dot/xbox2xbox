//! Command-line entry point for xbox2xbox.
//!
//! Phase 0 keeps only the skeleton: logging and a version line. The commands
//! (`inspect`, `census`, `translate`, `run`, `replay`, ...) arrive with the
//! subsystems they exercise; see AGENTS.md, section 5.10.

fn main() {
    x2x_core::logging::init("info");
    println!("x2x {} (skeleton)", env!("CARGO_PKG_VERSION"));
}
