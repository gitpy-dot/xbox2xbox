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

    // The MSVC linker recognizes these section names directly. GNU needs an
    // assembler-declared TLS section; Rust's link_section does not set SHF_TLS.
    #[cfg(all(windows, not(target_env = "gnu")))]
    #[used]
    #[unsafe(link_section = ".tls$AAA")]
    static TLS_START: u8 = 0;

    // One past the template: .tls$ZZZ sorts after every .tls$AAA payload.
    #[cfg(all(windows, not(target_env = "gnu")))]
    #[used]
    #[unsafe(link_section = ".tls$ZZZ")]
    static TLS_END: u8 = 0;

    // Without the CRT's tlssup.obj the linker emits no TLS directory, so the
    // image declares its own, exactly like the GNU fixture's C source does.
    #[cfg(all(windows, not(target_env = "gnu")))]
    #[used]
    static TLS_CALLBACKS: [usize; 1] = [0];

    #[cfg(all(windows, not(target_env = "gnu")))]
    #[repr(C)]
    struct TlsDirectory64 {
        start: *const u8,
        end: *const u8,
        index: *const u32,
        callbacks: *const usize,
        zero_fill: u32,
        characteristics: u32,
    }

    // SAFETY: the raw pointers name this image's own statics; only the Windows
    // loader writes through the index pointer, after the image is mapped.
    #[cfg(all(windows, not(target_env = "gnu")))]
    unsafe impl Sync for TlsDirectory64 {}

    #[cfg(all(windows, not(target_env = "gnu")))]
    #[used]
    #[unsafe(export_name = "_tls_used")]
    static TLS_DIRECTORY: TlsDirectory64 = TlsDirectory64 {
        start: &raw const TLS_START,
        end: &raw const TLS_END,
        index: &raw const TLS_INDEX,
        callbacks: TLS_CALLBACKS.as_ptr(),
        zero_fill: 0,
        characteristics: 0,
    };

    #[cfg(all(windows, target_env = "gnu"))]
    core::arch::global_asm!(
        ".section .tls,\"r\"",
        ".globl x2x_probe_tls_sentinel",
        "x2x_probe_tls_sentinel:",
        ".byte 0",
    );

    /// The loader redirects this image's TLS index after mapping.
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

// Modern msvcrt.lib no longer provides these, and the no-CRT link
// (/NODEFAULTLIB) pulls in core objects that reference them. Volatile byte
// loops keep LLVM from recognizing the idiom and emitting a recursive call.
#[cfg(all(windows, not(target_env = "gnu")))]
mod crt_substitutes {
    #![allow(non_snake_case)]

    use core::ffi::{c_int, c_void};

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memcpy(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
        let (dst, src) = (dst as *mut u8, src as *const u8);
        // SAFETY: the caller guarantees n bytes of valid, non-overlapping memory.
        unsafe {
            for i in 0..n {
                dst.add(i).write_volatile(src.add(i).read_volatile());
            }
        }
        dst as *mut c_void
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memset(dst: *mut c_void, value: c_int, n: usize) -> *mut c_void {
        let dst = dst as *mut u8;
        // SAFETY: the caller guarantees n bytes of valid writable memory.
        unsafe {
            for i in 0..n {
                dst.add(i).write_volatile(value as u8);
            }
        }
        dst as *mut c_void
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int {
        let (a, b) = (a as *const u8, b as *const u8);
        // SAFETY: the caller guarantees n bytes of valid readable memory.
        unsafe {
            for i in 0..n {
                let (x, y) = (a.add(i).read_volatile(), b.add(i).read_volatile());
                if x != y {
                    return i32::from(x) - i32::from(y);
                }
            }
        }
        0
    }

    // Referenced only by unwind tables; panic=abort means it is never called.
    #[unsafe(no_mangle)]
    pub extern "C" fn __CxxFrameHandler3() -> ! {
        loop {
            core::hint::spin_loop();
        }
    }

    // MSVC's float-usage marker; the CRT normally defines it.
    #[unsafe(no_mangle)]
    #[used]
    pub static _fltused: u32 = 0x9875;
}

#[cfg(windows)]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
