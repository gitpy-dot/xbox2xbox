//! Static TLS redirection for an executable mapped as a DLL.
//!
//! Windows gives a newly mapped DLL a TLS index other than zero. Code built as
//! an executable may therefore load `gs:[0x58]` (the TLS array) and use slot
//! zero directly. After mapping, and before any title code runs, this module
//! replaces only the exact nine-byte `mov r64, gs:[0x58]` loader hook with a
//! call to a thunk returning `&tls_array[assigned_index]`. The image's CRT
//! `_tls_index` is then zero so code that adds it does not index twice.
//!
//! This is the same generic exe-as-DLL mechanism as VIctory-7900XTX's
//! `victory-loader/src/tls.rs` (GPL-3.0-or-later), not a game-specific patch.
//! `prepare` itself never changes executable bytes.
//!
//! shortcut: the reference scans for the exact byte pattern rather than
//! decoding instruction boundaries. It checked all 53,246 hits in its title
//! against a full disassembly. A title with a false-positive data pattern
//! needs a decoded/site-based variant here before it can be considered safe.

use std::ffi::c_void;

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
    VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use x2x_pe::ImageInfo;

const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const TLS64_ADDRESS_OF_INDEX: usize = 16;
const LOAD_LEN: usize = 9;
const THUNK_SIZE: usize = 32;

/// Redirects exe-style TLS-array loads. Returns the number of hooks installed.
///
/// # Safety
/// `base` is the mapped image described by `info`, and no title code runs yet.
pub(crate) unsafe fn redirect(base: usize, info: &ImageInfo) -> Result<usize> {
    let Some(tls) = &info.tls else {
        return Ok(0);
    };
    let index_field = base
        .checked_add(tls.directory_rva as usize)
        .and_then(|at| at.checked_add(TLS64_ADDRESS_OF_INDEX))
        .ok_or_else(|| anyhow::anyhow!("TLS index field overflows the address space"))?;
    // SAFETY: the TLS directory is inside the mapped image; Windows relocated
    // its index pointer and wrote the assigned index before mapping returned.
    let index_at = unsafe { (index_field as *const usize).read_unaligned() as *mut u32 };
    if index_at.is_null() {
        bail!("mapped image has a null TLS index pointer");
    }
    // SAFETY: as above; the pointer names the image's writable index DWORD.
    let index = unsafe { index_at.read_unaligned() };
    if index == 0 {
        return Ok(0);
    }

    let thunks = thunks(near(base, info.size_of_image as usize)?, index)?;
    let mut patched = 0;
    for section in info
        .sections
        .iter()
        .filter(|section| section.characteristics & SCN_MEM_EXECUTE != 0)
    {
        if section.virtual_size == 0 {
            continue;
        }
        let start = base
            .checked_add(section.rva as usize)
            .ok_or_else(|| anyhow::anyhow!("executable section overflows the address space"))?;
        let len = section.virtual_size as usize;
        let mut old = 0;
        // SAFETY: the section is part of the mapped image.
        if unsafe {
            VirtualProtect(
                start as *const c_void,
                len,
                PAGE_EXECUTE_READWRITE,
                &mut old,
            )
        } == 0
        {
            bail!(
                "VirtualProtect(TLS code) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: the section is writable now, and no title code runs yet.
        let code = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        patched += patch(code, start, thunks);
        // SAFETY: restores the section's original protection.
        unsafe {
            VirtualProtect(start as *const c_void, len, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as *const c_void, len);
        }
    }

    // If the image has no exe-style loads, its loader-assigned index is already
    // correct. Otherwise CRT code must not add the index a second time after a
    // redirected load has produced &tls_array[index].
    if patched != 0 {
        // SAFETY: the index DWORD is inside the mapped image's writable data.
        unsafe { index_at.write_unaligned(0) };
    }
    tracing::info!(index, patched, "static TLS redirect complete");
    Ok(patched)
}

/// Rewrites each exact `mov r64, gs:[0x58]` as `call thunks[r]; nop4`.
fn patch(code: &mut [u8], at: usize, thunks: usize) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i + LOAD_LEN <= code.len() {
        let c = &code[i..i + LOAD_LEN];
        let rex = c[1];
        let reg = usize::from((c[3] >> 3) & 7) | if rex & 4 != 0 { 8 } else { 0 };
        if c[0] == 0x65
            && (rex == 0x48 || rex == 0x4c)
            && c[2] == 0x8b
            && c[3] & 0xc7 == 0x04
            && c[4..] == [0x25, 0x58, 0, 0, 0]
            && reg != 4
        {
            let Some(target) = thunks.checked_add(reg * THUNK_SIZE) else {
                i += 1;
                continue;
            };
            let Some(next) = at.checked_add(i + 5) else {
                i += 1;
                continue;
            };
            let rel = i128::from(target as u64) - i128::from(next as u64);
            let Some(rel) = i32::try_from(rel).ok() else {
                i += 1;
                continue;
            };
            code[i] = 0xe8;
            code[i + 1..i + 5].copy_from_slice(&rel.to_le_bytes());
            code[i + 5..i + 9].copy_from_slice(&[0x0f, 0x1f, 0x40, 0x00]);
            count += 1;
            i += LOAD_LEN;
        } else {
            i += 1;
        }
    }
    count
}

/// Fills one writable page with one thunk per register:
/// `mov r, gs:[0x58]; lea r, [r + index * 8]; ret`.
fn thunks(block: *mut u8, index: u32) -> Result<usize> {
    let disp = index
        .checked_mul(8)
        .ok_or_else(|| anyhow::anyhow!("TLS index offset overflow"))?
        .to_le_bytes();
    for reg in 0..16u8 {
        let (r, low) = (reg >> 3, reg & 7);
        let mut code = vec![0x65, 0x48 | r << 2, 0x8b, low << 3 | 4, 0x25, 0x58, 0, 0, 0];
        // LEA uses the same register as destination and base, so every
        // extended register needs both REX.R and REX.B.
        let rex = 0x48 | r << 2 | r;
        code.extend([rex, 0x8d, 0x80 | low << 3 | low]);
        if low == 4 {
            code.push(0x24); // SIB: [r12 + disp32]
        }
        code.extend(disp);
        code.push(0xc3);
        // SAFETY: the page has room for all 16 fixed-size thunks and is RW.
        unsafe {
            std::ptr::copy_nonoverlapping(
                code.as_ptr(),
                block.add(usize::from(reg) * THUNK_SIZE),
                code.len(),
            )
        };
    }
    let mut old = 0;
    // SAFETY: the page is our allocation and no thunk runs before it is sealed.
    if unsafe { VirtualProtect(block as *const c_void, 4096, PAGE_EXECUTE_READ, &mut old) } == 0 {
        bail!(
            "VirtualProtect(TLS thunks) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: flushes the cache for the newly generated instructions.
    unsafe {
        FlushInstructionCache(GetCurrentProcess(), block as *const c_void, 4096);
    }
    Ok(block as usize)
}

/// One writable page within rel32 reach of the image. Leaked for process life.
fn near(base: usize, size: usize) -> Result<*mut u8> {
    const GRANULE: usize = 0x1_0000;
    if size >= 1 << 30 {
        bail!("image too large for TLS thunks within rel32 reach");
    }
    let above = base
        .checked_add(size)
        .and_then(|end| end.checked_add(GRANULE - 1))
        .map(|end| end & !(GRANULE - 1))
        .ok_or_else(|| anyhow::anyhow!("image end overflows the address space"))?;
    for k in 0..(1usize << 14) {
        for hint in [
            base.checked_sub((k + 1) * GRANULE),
            above.checked_add(k * GRANULE),
        ] {
            let Some(hint) = hint else {
                continue;
            };
            // SAFETY: asks Windows for a fresh page at the hint or null.
            let page = unsafe {
                VirtualAlloc(
                    hint as *const c_void,
                    4096,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if !page.is_null() {
                return Ok(page.cast());
            }
        }
    }
    bail!("no free page near the image for TLS thunks")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tls_array() -> usize {
        let array: usize;
        // SAFETY: reads the current thread's TEB.ThreadLocalStoragePointer.
        unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array) };
        array
    }

    #[test]
    fn redirect_reads_the_mapped_index_patches_code_and_clears_the_index() {
        // SAFETY: null requests any address; the returned page is ours alone.
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                0x1000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        };
        assert!(!page.is_null());
        let base = page as usize;
        // SAFETY: the non-null allocation is 0x1000 writable bytes and is not shared.
        let bytes = unsafe { std::slice::from_raw_parts_mut(page.cast::<u8>(), 0x1000) };
        bytes[0x100..0x10a].copy_from_slice(&[0x65, 0x48, 0x8b, 0x04, 0x25, 0x58, 0, 0, 0, 0xc3]);
        bytes[0x210..0x218].copy_from_slice(&(base as u64 + 0x300).to_le_bytes());
        bytes[0x300..0x304].copy_from_slice(&3u32.to_le_bytes());
        let info = ImageInfo {
            machine: 0x8664,
            characteristics: 0,
            timestamp: 0,
            subsystem: 0,
            dll_characteristics: 0,
            image_base: 0,
            size_of_image: 0x1000,
            entry_rva: 0x100,
            stack_reserve: 0,
            stack_commit: 0,
            sections: vec![x2x_pe::SectionInfo {
                name: ".text".into(),
                rva: 0,
                virtual_size: 0x1000,
                file_offset: 0,
                file_size: 0,
                characteristics: SCN_MEM_EXECUTE,
            }],
            imports: Vec::new(),
            delay_imports: Vec::new(),
            exports: Vec::new(),
            tls: Some(x2x_pe::TlsInfo {
                directory_rva: 0x200,
                callbacks_va: 0,
                callback_rvas: Vec::new(),
            }),
            has_relocations: false,
            has_exception_table: false,
            has_load_config: false,
            codeview: None,
        };
        // SAFETY: the page and synthetic metadata above describe this allocation;
        // no unrelated code runs while its single instruction is patched.
        assert_eq!(unsafe { redirect(base, &info) }.unwrap(), 1);
        // SAFETY: the index DWORD remains inside our live page.
        assert_eq!(
            unsafe {
                // SAFETY: the index DWORD remains inside our live page.
                (base as *const u8)
                    .add(0x300)
                    .cast::<u32>()
                    .read_unaligned()
            },
            0
        );
        // SAFETY: the patched synthetic function consists of a call and return.
        let call: extern "system" fn() -> usize = unsafe { std::mem::transmute(base + 0x100) };
        assert_eq!(call(), tls_array() + 3 * 8);
        // SAFETY: the synthetic function has returned and no thunk refers to this page.
        unsafe { windows_sys::Win32::System::Memory::VirtualFree(page, 0, 0x8000) };
    }

    #[test]
    fn loads_become_calls_that_yield_the_assigned_slot() {
        let page = near(tls_array as *const () as usize, 0).unwrap();
        let thunks = thunks(near(page as usize, 4096).unwrap(), 3).unwrap();
        let cases: [(&[u8], u8, u8, &[u8]); 4] = [
            (&[], 0x48, 0x04, &[0xc3]),
            (&[], 0x4c, 0x04, &[0x4c, 0x89, 0xc0, 0xc3]),
            (
                &[0x31, 0xc9], // Zero the legacy base RCX.
                0x4c,
                0x0c,
                &[0x4c, 0x89, 0xc8, 0xc3], // Return R9.
            ),
            (
                &[0x41, 0x54],
                0x4c,
                0x24,
                &[0x4c, 0x89, 0xe0, 0x41, 0x5c, 0xc3],
            ),
        ];
        for (before, rex, modrm, after) in cases {
            let mut code = before.to_vec();
            code.extend([0x65, rex, 0x8b, modrm, 0x25, 0x58, 0, 0, 0]);
            code.extend(after);
            // SAFETY: the page is ours and currently writable.
            let bytes = unsafe { std::slice::from_raw_parts_mut(page, code.len()) };
            bytes.copy_from_slice(&code);
            assert_eq!(patch(bytes, page as usize, thunks), 1);
            let mut old = 0;
            // SAFETY: our page, made executable to run the synthetic hook.
            unsafe { VirtualProtect(page as *const c_void, 4096, PAGE_EXECUTE_READ, &mut old) };
            // SAFETY: the page holds the patched load and a return.
            let call: extern "system" fn() -> usize = unsafe { std::mem::transmute(page) };
            assert_eq!(call(), tls_array() + 3 * 8, "REX {rex:#x} ModRM {modrm:#x}");
            // SAFETY: our page, restored to writable for the next case.
            unsafe { VirtualProtect(page as *const c_void, 4096, PAGE_READWRITE, &mut old) };
        }
    }
}
