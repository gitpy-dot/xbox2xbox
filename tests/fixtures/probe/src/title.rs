//! Minimal synthetic title-shipped DLL used to test the title import tier.
//!
//! It deliberately has no imports or lifecycle callbacks and contains no game data.

#![cfg_attr(windows, no_std)]
#![allow(non_snake_case)]
// Synthetic title exports are intentionally exempt from the naming lint.

#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn X2XProbeTitleValue() -> u32 {
    0x5151
}

#[cfg(not(windows))]
pub fn placeholder() {}

#[cfg(all(windows, target_env = "gnu"))]
core::arch::global_asm!(
    ".weak rust_eh_personality",
    "rust_eh_personality:",
    "xor eax, eax",
    "ret",
);

#[cfg(windows)]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
