//! Exception and panic reports with `module+rva` fault and stack names.
//!
//! Adapted from VIctory-7900XTX's `victory-loader/src/crash.rs` under
//! GPL-3.0-or-later. This phase ports reporting and unwinding, not the
//! reference's AMD instruction emulation.

use std::collections::VecDeque;
use std::ptr::null_mut;
use std::sync::{Mutex, Once, OnceLock};

use windows_sys::Win32::Foundation::{
    EXCEPTION_ACCESS_VIOLATION, EXCEPTION_BREAKPOINT, EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO, EXCEPTION_PRIV_INSTRUCTION, EXCEPTION_STACK_OVERFLOW, HMODULE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, EXCEPTION_POINTERS, RtlLookupFunctionEntry,
    RtlVirtualUnwind, SetUnhandledExceptionFilter, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
const MAX_FRAMES: usize = 40;

static LOG: OnceLock<std::path::PathBuf> = OnceLock::new();
static INSTALLED: Once = Once::new();
static SAID: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
const SAID_LINES: usize = 8;

/// Appends unhandled exceptions and panics to `file`, as well as printing them.
/// Refuses a log path inside the repository.
pub fn log_crashes_to(file: std::path::PathBuf) {
    if let Err(error) = x2x_core::ensure_outside_repo(&file) {
        tracing::error!(path = %file.display(), %error, "crash log must be outside the repository");
        return;
    }
    if LOG.set(file).is_err() {
        return;
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        append_to_log(&format!(
            "x2x-loader: panic on thread {:?}: {info}\n{}",
            std::thread::current().name().unwrap_or("?"),
            title_output()
        ));
    }));
}

/// Prints and appends a non-exception failure, such as a host GPU failure.
pub fn log_crash(text: &str) {
    let text = format!("{text}\n{}", title_output());
    eprint!("{text}");
    append_to_log(&text);
}

fn append_to_log(text: &str) {
    use std::io::Write;
    let Some(file) = LOG.get() else {
        return;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
    {
        let _ = write!(
            file,
            "unix time {now}, process {}\n{text}\n",
            std::process::id()
        );
    }
}

/// Keeps one title debug-output line for the next report.
pub fn note_title_output(line: &str) {
    if line.is_empty() {
        return;
    }
    let mut said = SAID.lock().unwrap_or_else(|error| error.into_inner());
    if said.len() == SAID_LINES {
        said.pop_front();
    }
    said.push_back(line.to_owned());
}

fn title_output() -> String {
    let Ok(said) = SAID.try_lock() else {
        return String::new();
    };
    said.iter()
        .map(|line| format!("  title said: {line}\n"))
        .collect()
}

/// Installs a vectored first-chance reporter and an unhandled-exception
/// filter. Call once before running title code.
pub fn report_crashes() {
    INSTALLED.call_once(|| {
        unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
            // SAFETY: the system passes the exception being dispatched.
            unsafe { report_unhandled(info) };
            EXCEPTION_CONTINUE_SEARCH
        }
        // SAFETY: both handlers only read the exception supplied by Windows.
        unsafe {
            AddVectoredExceptionHandler(0, Some(handler));
            SetUnhandledExceptionFilter(Some(filter));
        }
    });
}

const FATAL: [i32; 6] = [
    EXCEPTION_ACCESS_VIOLATION,
    EXCEPTION_ILLEGAL_INSTRUCTION,
    EXCEPTION_PRIV_INSTRUCTION,
    EXCEPTION_INT_DIVIDE_BY_ZERO,
    EXCEPTION_STACK_OVERFLOW,
    EXCEPTION_BREAKPOINT,
];

unsafe extern "system" fn handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    // SAFETY: the system passes valid exception pointers.
    if FATAL.contains(&unsafe { (*(*info).ExceptionRecord).ExceptionCode }) {
        // SAFETY: `info` is the valid exception pointer supplied by Windows.
        unsafe { report("first-chance exception", info, false) };
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Reports an unhandled exception from an unhandled-exception filter.
///
/// # Safety
/// `info` must point to the exception currently being dispatched.
pub unsafe fn report_unhandled(info: *const EXCEPTION_POINTERS) {
    // SAFETY: forwarded from the caller.
    unsafe { report("unhandled exception", info, true) };
}

/// Reads at most 15 instruction bytes without crossing the faulting page.
///
/// # Safety
/// `at`'s page is readable.
unsafe fn instruction_bytes(at: usize) -> String {
    let len = (0x1000 - (at & 0xfff)).min(15);
    // SAFETY: the CPU fetched an instruction at `at`, so its page is readable.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
    let mut text = String::with_capacity(len * 3);
    for (index, byte) in bytes.iter().enumerate() {
        if index != 0 {
            text.push(' ');
        }
        use std::fmt::Write;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// # Safety
/// See [`report_unhandled`].
unsafe fn report(what: &str, info: *const EXCEPTION_POINTERS, to_file: bool) {
    // SAFETY: the system passes valid exception pointers.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
    let code = record.ExceptionCode;
    let at = record.ExceptionAddress as usize;
    let detail = if code == EXCEPTION_ACCESS_VIOLATION {
        let kind = match record.ExceptionInformation[0] {
            0 => "read",
            1 => "write",
            _ => "execute",
        };
        format!(
            " ({kind} {:#x}: {})",
            record.ExceptionInformation[1],
            memory_at(record.ExceptionInformation[1])
        )
    } else if code == EXCEPTION_ILLEGAL_INSTRUCTION || code == EXCEPTION_PRIV_INSTRUCTION {
        // SAFETY: the CPU refused the instruction at `at`, so it fetched it.
        format!(" (code {})", unsafe { instruction_bytes(at) })
    } else {
        String::new()
    };

    let mut text = String::new();
    let mut line = |line: String| {
        eprintln!("{line}");
        text.push_str(&line);
        text.push('\n');
    };
    line(format!(
        "x2x-loader: {what} {:#010x} at {}{detail}",
        code as u32,
        locate(at)
    ));
    line(format!(
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        context.Rax,
        context.Rbx,
        context.Rcx,
        context.Rdx,
        context.Rsi,
        context.Rdi,
        context.Rsp,
        context.Rbp
    ));
    line(format!(
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        context.R8,
        context.R9,
        context.R10,
        context.R11,
        context.R12,
        context.R13,
        context.R14,
        context.R15
    ));
    for (index, pc) in unwind(*context).into_iter().enumerate() {
        line(format!("  #{index:<2} {}", locate(pc as usize)));
    }
    if to_file {
        let said = title_output();
        eprint!("{said}");
        text.push_str(&said);
        append_to_log(&text);
    }
}

/// Return addresses of the faulting thread's frames, up to [`MAX_FRAMES`].
fn unwind(context: CONTEXT) -> Vec<u64> {
    let (mut low, mut high) = (0, 0);
    // SAFETY: writes the current thread's stack bounds.
    unsafe { GetCurrentThreadStackLimits(&mut low, &mut high) };
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_into(context, low, high, &mut frames);
    frames
}

/// `CONTEXT` at the 16-byte alignment required by Windows unwind APIs.
#[repr(C, align(16))]
struct Aligned16(CONTEXT);

/// Unwinds into a caller-provided buffer without allocating.
fn unwind_into(context: CONTEXT, low: usize, high: usize, frames: &mut Vec<u64>) {
    // RtlVirtualUnwind uses aligned 16-byte stores; windows-sys does not
    // declare that alignment, so keep our copy in an aligned wrapper.
    let mut aligned = Aligned16(context);
    let context = &mut aligned.0;
    frames.push(context.Rip);
    while frames.len() < MAX_FRAMES {
        let Some(next) = (context.Rsp as usize).checked_add(8) else {
            break;
        };
        if (context.Rsp as usize) < low || next > high {
            break;
        }
        let mut image = 0;
        // SAFETY: looks up unwind metadata covering `Rip`, if any.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, null_mut()) };
        if entry.is_null() {
            // SAFETY: `rsp..rsp + 8` lies inside this thread's stack.
            context.Rip = unsafe { (context.Rsp as *const u64).read() };
            context.Rsp += 8;
        } else {
            let (mut data, mut frame) = (null_mut(), 0);
            // SAFETY: `entry` belongs to `image`; `context` is our aligned copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    null_mut(),
                )
            };
        }
        if context.Rip == 0 {
            break;
        }
        frames.push(context.Rip);
    }
}

/// `module+rva` for an address in a loaded image, or the bare address.
pub fn locate(address: usize) -> String {
    module_of(address).unwrap_or_else(|| format!("{address:#x}"))
}

fn module_of(address: usize) -> Option<String> {
    let mut module: HMODULE = null_mut();
    // SAFETY: looks up the module containing `address`; takes no reference.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            address as *const u16,
            &mut module,
        )
    };
    if found == 0 {
        return None;
    }
    let mut path = [0u16; 260];
    // SAFETY: `module` is loaded and the buffer length is passed.
    let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) };
    let path = String::from_utf16_lossy(&path[..len as usize]);
    let name = path.rsplit('\\').next().unwrap_or(&path);
    Some(format!("{name}+{:#x}", address - module as usize))
}

/// A short description of the memory an access violation named.
fn memory_at(address: usize) -> String {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_EXECUTE_READ,
        PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
        PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    // SAFETY: zeroed is valid for this out parameter.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: queries address-space bookkeeping, not `address` itself.
    if unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) } == 0 {
        return "outside the address space".into();
    }
    let protection = match info.State {
        MEM_FREE => return "nothing mapped there".into(),
        MEM_RESERVE => return "reserved, never committed".into(),
        _ if info.Protect & PAGE_GUARD != 0 => return "a guard page".into(),
        _ => match info.Protect & 0xff {
            PAGE_NOACCESS => "no access",
            PAGE_READONLY => "read-only",
            PAGE_READWRITE => "read-write",
            PAGE_WRITECOPY => "copy-on-write",
            PAGE_EXECUTE => "execute-only",
            PAGE_EXECUTE_READ => "read-execute",
            PAGE_EXECUTE_READWRITE => "read-write-execute",
            PAGE_EXECUTE_WRITECOPY => "copy-on-write executable",
            _ => "unknown protection",
        },
    };
    format!("{protection}; {}", locate(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_names_the_containing_test_module() {
        let located = locate(locate as *const () as usize);
        assert!(located.contains('+'), "{located}");
        let (module, _) = located.rsplit_once('+').expect("module+rva");
        assert!(!module.is_empty(), "{located}");
    }
}
