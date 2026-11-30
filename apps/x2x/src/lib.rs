//! Inspection, shader tooling, synthetic replay and loader/HLE startup for `x2x`.
//!
//! Rendering functions return strings where practical so their contracts can
//! be tested without capturing stdout or relying on a terminal. `run` maps
//! without execution by default; `--execute` starts only a caller-supplied
//! image. No command in this crate initializes a GPU.

pub mod census;
pub mod config;
pub mod inspect;
pub mod replay;
pub mod run;
pub mod shader_info;
pub mod shaders;

// The CLI manifest intentionally remains independent of `x2x-title`. Compile
// its existing, self-contained CPU replay model into this crate so `x2x replay`
// uses the same format and validation rather than a second implementation.
#[rustfmt::skip]
#[path = "../../../crates/x2x-title/src/replay.rs"]
pub mod synthetic_replay;

macro_rules! line {
    ($out:expr, $($arg:tt)*) => {{
        $out.push_str(&format!($($arg)*));
        $out.push('\n');
    }};
}

pub(crate) use line;
