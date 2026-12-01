//! No-std synthetic EXE used to test entry startup and static TLS redirection.
//!
//! Rust would normally supply a CRT entry that exits the host process when the
//! mapped EXE's entry returns. This image has our own tiny entry and no CRT, so
//! a test can invoke it safely after Windows maps it as a DLL.

#![cfg_attr(windows, no_main, no_std)]
#![cfg_attr(windows, allow(non_snake_case))]

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod executable_probe {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low: *mut usize, high: *mut usize);
    }

    // The MSVC linker recognizes this section name directly. GNU needs an
    // assembler-declared TLS section; Rust's link_section does not set SHF_TLS.
    #[cfg(all(windows, not(target_env = "gnu")))]
    #[used]
    #[unsafe(link_section = ".tls$AAA")]
    static mut TLS_SENTINEL: u8 = 0;

    #[cfg(all(windows, target_env = "gnu"))]
    core::arch::global_asm!(
        ".section .tls,\"r\"",
        ".globl x2x_probe_tls_sentinel",
        "x2x_probe_tls_sentinel:",
        ".byte 0",
    );

    /// MSVC's TLS support object supplies its own index.
    #[cfg(target_env = "gnu")]
    #[used]
    #[unsafe(export_name = "_tls_index")]
    static mut TLS_INDEX: u32 = 0;

    /// Called by the test on a new Windows thread with an 8 MiB stack reserve.
    ///
    /// # Safety
    /// The image must have been mapped by the loader before this is called.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn probe_entry() -> u32 {
        // This is deliberately the console EXE form: the Windows loader gives
        // an EXE mapped as a DLL a nonzero _tls_index. The loader's generic
        // post-map hook turns this exact instruction into a helper call that
        // returns a pointer to the assigned TLS-array slot.
        let assigned_slot: usize;
        // SAFETY: gs:[0x58] is the Windows x64 TLS array and is readable here.
        unsafe {
            core::arch::asm!(
                "mov {slot}, gs:[0x58]",
                slot = out(reg) assigned_slot,
                options(nostack, preserves_flags),
            );
        }

        // Read the array base through a different SIB encoding so the loader's
        // exact-pattern redirect does not rewrite this control read.
        let tls_array: usize;
        // SAFETY: rcx is zeroed, making gs:[rcx + 0x58] the same readable field;
        // rax receives the array base.
        unsafe {
            core::arch::asm!(
                "xor ecx, ecx",
                "mov rax, gs:[rcx + 0x58]",
                out("rcx") _,
                out("rax") tls_array,
                options(nostack),
            );
        }

        let mut low = 0usize;
        let mut high = 0usize;
        // SAFETY: both pointers refer to live local usize values.
        unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
        let span = high.wrapping_sub(low);

        let result = if assigned_slot >= tls_array
            && assigned_slot.wrapping_sub(tls_array).is_multiple_of(8)
        {
            (span & u32::MAX as usize) as u32
        } else {
            // A failed redirect is observable to the test, not ignored.
            0xdead_0001
        };
        result
    }
}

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
