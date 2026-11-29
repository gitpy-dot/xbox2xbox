//! A synthetic stand-in for a title, used by loader and HLE tests.
//!
//! It is our own code and contains nothing from any game. Loader integration
//! tests build it on demand and exercise import binding, TLS redirection,
//! threads and crash reporting against it.
//!
//! Built out in phase 1 (see AGENTS.md).

/// A value a test can read back to prove the probe ran.
pub fn answer() -> u32 {
    42
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_probe_runs() {
        assert_eq!(super::answer(), 42);
    }
}
