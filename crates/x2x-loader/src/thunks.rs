//! Generated stubs for imports no resolver supplied.
//!
//! Each 32-byte x64 thunk passes a leaked [`ImportSite`] in `rcx` to
//! [`unimplemented_import`] and tail-jumps there. The original return address
//! stays on the stack, so `ReturnZero` behaves like a function returning zero.
//! Thunk memory is executable for the rest of the process and is intentionally
//! leaked.
//!
//! Ported from VIctory-7900XTX's `victory-loader/src/thunks.rs` under
//! GPL-3.0-or-later.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::{
    DebugBreak, FlushInstructionCache, IsDebuggerPresent,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const THUNK_SIZE: usize = 32;

/// What an unresolved import does when the title calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnimplementedPolicy {
    /// Name the import in the crash log and terminate the process.
    Trap,
    /// Log once and return zero.
    ReturnZero,
}

/// One leaked unresolved import and its call counter.
pub struct ImportSite {
    pub dll: String,
    pub symbol: String,
    pub policy: UnimplementedPolicy,
    pub calls: AtomicU64,
    logged: OnceLock<()>,
}

impl ImportSite {
    pub fn new(dll: String, symbol: String, policy: UnimplementedPolicy) -> Self {
        Self {
            dll,
            symbol,
            policy,
            calls: AtomicU64::new(0),
            logged: OnceLock::new(),
        }
    }
}

/// Number of generated-stub calls since process start.
static CALLS: AtomicU64 = AtomicU64::new(0);

pub fn unimplemented_call_count() -> u64 {
    CALLS.load(Ordering::Relaxed)
}

extern "system" fn unimplemented_import(site: *mut ImportSite) -> u64 {
    // SAFETY: generated thunks pass the leaked ImportSite they were built for.
    let site = unsafe { &*site };
    site.calls.fetch_add(1, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
    match site.policy {
        UnimplementedPolicy::ReturnZero => {
            if site.logged.set(()).is_ok() {
                tracing::warn!(
                    dll = %site.dll,
                    symbol = %site.symbol,
                    "unimplemented title import returned zero"
                );
            }
            0
        }
        UnimplementedPolicy::Trap => {
            crate::crash::log_crash(&format!(
                "x2x-loader: unimplemented import {}!{} called",
                site.dll, site.symbol
            ));
            // SAFETY: both APIs only query or enter the current debugger.
            unsafe {
                if IsDebuggerPresent() != 0 {
                    DebugBreak();
                }
            }
            std::process::abort();
        }
    }
}

fn thunk_bytes(site: *const ImportSite) -> [u8; THUNK_SIZE] {
    let mut code = [0xcc; THUNK_SIZE];
    code[..2].copy_from_slice(&[0x48, 0xb9]); // mov rcx, imm64
    code[2..10].copy_from_slice(&(site as usize as u64).to_le_bytes());
    code[10..12].copy_from_slice(&[0x48, 0xb8]); // mov rax, imm64
    code[12..20].copy_from_slice(&(unimplemented_import as *const () as u64).to_le_bytes());
    code[20..22].copy_from_slice(&[0xff, 0xe0]); // jmp rax
    code
}

/// One RW allocation of generated thunks, sealed RX before use.
pub(crate) struct ThunkBlock {
    base: *mut u8,
    len: usize,
    used: usize,
}

impl ThunkBlock {
    pub(crate) fn new(count: usize) -> Result<Self> {
        let len = count
            .checked_mul(THUNK_SIZE)
            .ok_or_else(|| anyhow::anyhow!("too many unimplemented imports"))?;
        if len == 0 {
            bail!("cannot allocate an empty thunk block");
        }
        // SAFETY: reserves fresh private memory; null means allocation failed.
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        } as *mut u8;
        if base.is_null() {
            bail!(
                "VirtualAlloc(unimplemented thunks) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(Self { base, len, used: 0 })
    }

    pub(crate) fn emit(&mut self, site: &'static ImportSite) -> Result<usize> {
        if self.len - self.used < THUNK_SIZE {
            bail!("unimplemented thunk block is full");
        }
        // SAFETY: the capacity check guarantees `used..used + THUNK_SIZE` is
        // inside this allocation, whose pointer is kept valid for the process.
        let at = unsafe { self.base.add(self.used) };
        let code = thunk_bytes(site);
        // SAFETY: `at..at + THUNK_SIZE` lies in our writable allocation.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), at, THUNK_SIZE);
        }
        self.used += THUNK_SIZE;
        Ok(at as usize)
    }

    pub(crate) fn seal(&self) -> Result<()> {
        let mut old = 0;
        // SAFETY: the whole allocation is ours and no thunk runs before this returns.
        if unsafe {
            VirtualProtect(
                self.base as *const c_void,
                self.len,
                PAGE_EXECUTE_READ,
                &mut old,
            )
        } == 0
        {
            bail!(
                "VirtualProtect(unimplemented thunks) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: flushes the instruction cache for our newly written code.
        unsafe {
            FlushInstructionCache(GetCurrentProcess(), self.base as *const c_void, self.len);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_stub_returns_zero_and_counts_the_call() {
        let site: &'static ImportSite = Box::leak(Box::new(ImportSite::new(
            "synthetic.dll".into(),
            "SyntheticImport".into(),
            UnimplementedPolicy::ReturnZero,
        )));
        let mut block = ThunkBlock::new(1).unwrap();
        let address = block.emit(site).unwrap();
        block.seal().unwrap();

        let before = unimplemented_call_count();
        // SAFETY: the block holds one sealed thunk with the system ABI.
        let call: extern "system" fn(u64, u64, u64, u64) -> u64 =
            unsafe { std::mem::transmute(address) };
        assert_eq!(call(1, 2, 3, 4), 0);
        assert_eq!(site.calls.load(Ordering::Relaxed), 1);
        assert_eq!(unimplemented_call_count(), before + 1);
    }
}
