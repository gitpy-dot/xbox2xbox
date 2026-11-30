//! Thread lifecycle notifications for mapped title images.
//!
//! Prepared images have no active entry point or TLS callbacks, so Windows
//! cannot tell them about thread starts and ends. A callback linked into our
//! own `.CRT$XLAV` section forwards those notices to attached images in load
//! order (reverse order for detach).
//!
//! Ported from VIctory-7900XTX's `victory-loader/src/threads.rs` under
//! GPL-3.0-or-later.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::{DLL_PROCESS_DETACH, DLL_THREAD_ATTACH, DLL_THREAD_DETACH, LoadedImage};

struct Mapped {
    image: Arc<LoadedImage>,
    attached: bool,
    quiet: bool,
}

static IMAGES: Mutex<Vec<Mapped>> = Mutex::new(Vec::new());

fn images() -> std::sync::MutexGuard<'static, Vec<Mapped>> {
    IMAGES.lock().unwrap_or_else(|error| error.into_inner())
}

pub(crate) fn mapped(image: &LoadedImage) {
    // SAFETY: reads our own static so the linker retains its CRT section.
    unsafe { std::ptr::from_ref(&ON_THREAD).read_volatile() };
    let image = Arc::new(image.clone());
    let mut images = images();
    images.retain(|mapped| mapped.image.base() != image.base());
    images.push(Mapped {
        image,
        attached: false,
        quiet: false,
    });
}

pub(crate) fn attached(base: usize) {
    let mut images = images();
    if let Some(index) = images.iter().position(|mapped| mapped.image.base() == base) {
        let mut mapped = images.remove(index);
        mapped.attached = true;
        images.push(mapped);
    }
    static AT_EXIT: std::sync::Once = std::sync::Once::new();
    // SAFETY: registers our function with the host CRT's exit table.
    AT_EXIT.call_once(|| unsafe {
        atexit(detach_all);
    });
}

pub(crate) fn detached(base: usize) {
    if let Some(mapped) = images()
        .iter_mut()
        .find(|mapped| mapped.image.base() == base)
    {
        mapped.attached = false;
    }
}

unsafe extern "C" {
    fn atexit(function: extern "C" fn()) -> i32;
}

static EXITING: AtomicBool = AtomicBool::new(false);
const DETACH_DEADLINE: Duration = Duration::from_secs(5);
static BEFORE_THREAD_SHUTDOWN: OnceLock<fn()> = OnceLock::new();

/// Runs the title runner's final save while worker threads can still release
/// locks, before process-exit detach.
pub fn set_before_thread_shutdown(save: fn()) {
    let _ = BEFORE_THREAD_SHUTDOWN.set(save);
}

/// Process-exit order: title exit functions have run, other threads end, then
/// attached images receive `DLL_PROCESS_DETACH` in reverse initialization order.
extern "C" fn detach_all() {
    let attached: Vec<_> = images()
        .iter_mut()
        .filter(|mapped| mapped.attached)
        .map(|mapped| {
            mapped.attached = false;
            mapped.image.clone()
        })
        .collect();
    let (dlls, exes): (Vec<_>, Vec<_>) = attached
        .into_iter()
        .rev()
        .partition(|image| image.info().is_dll());
    tracing::info!(
        images = dlls.len() + exes.len(),
        "process exit: ending other threads, detaching title images"
    );
    EXITING.store(true, Ordering::SeqCst);

    static WATCHDOG: AtomicU32 = AtomicU32::new(0);
    drop(std::thread::spawn(|| {
        // SAFETY: plain query of the calling thread.
        let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        WATCHDOG.store(id, Ordering::SeqCst);
        std::thread::sleep(DETACH_DEADLINE);
        end_process();
    }));

    // Starting the watchdog itself needs the loader and heap locks. A thread
    // ending while holding either can prevent it from starting, so bound this
    // wait by the same deadline.
    let waiting = Instant::now();
    let watchdog = loop {
        match WATCHDOG.load(Ordering::SeqCst) {
            0 if waiting.elapsed() >= DETACH_DEADLINE => end_process(),
            0 => std::thread::yield_now(),
            id => break id,
        }
    };

    if let Some(save) = BEFORE_THREAD_SHUTDOWN.get() {
        save();
    }
    end_other_threads(&[watchdog]);
    for image in dlls.iter().chain(&exes) {
        // SAFETY: images are attached and bound. A non-null reserved argument
        // tells their entry points the process is ending.
        unsafe {
            image.notify(
                DLL_PROCESS_DETACH,
                true,
                std::ptr::without_provenance_mut(1),
            )
        };
    }
}

/// Ends the process without allocating or taking a lock.
fn end_process() {
    // SAFETY: called only while this process is already exiting.
    unsafe {
        windows_sys::Win32::System::Threading::TerminateProcess(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            1,
        )
    };
}

/// Ends other process threads except this one, `keep`, and ntdll thread-pool
/// workers (which run no title code and refuse `TerminateThread`).
fn end_other_threads(keep: &[u32]) {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetCurrentThreadId, OpenThread, THREAD_QUERY_INFORMATION,
        THREAD_TERMINATE, TerminateThread,
    };

    // SAFETY: plain queries of the calling process and thread.
    let (process, me) = unsafe { (GetCurrentProcessId(), GetCurrentThreadId()) };
    let mut ended = std::collections::HashSet::new();
    loop {
        // SAFETY: snapshots this process's threads and walks a sized entry.
        let others: Vec<u32> = unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                break;
            }
            let mut entry = THREADENTRY32 {
                dwSize: size_of::<THREADENTRY32>() as u32,
                ..std::mem::zeroed()
            };
            let mut ids = Vec::new();
            let mut more = Thread32First(snapshot, &mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == process
                    && entry.th32ThreadID != me
                    && !keep.contains(&entry.th32ThreadID)
                {
                    ids.push(entry.th32ThreadID);
                }
                more = Thread32Next(snapshot, &mut entry) != 0;
            }
            CloseHandle(snapshot);
            ids
        };
        let new: Vec<u32> = others.into_iter().filter(|id| ended.insert(*id)).collect();
        if new.is_empty() {
            break;
        }
        for id in new {
            // SAFETY: a thread of this process, which is exiting.
            unsafe {
                let thread = OpenThread(THREAD_TERMINATE | THREAD_QUERY_INFORMATION, 0, id);
                if !thread.is_null() {
                    if !starts_in(thread, c"ntdll.dll") {
                        TerminateThread(thread, 0);
                    }
                    CloseHandle(thread);
                }
            }
        }
    }
}

pub(crate) fn unmapped(base: usize) {
    images().retain(|mapped| mapped.image.base() != base);
}

/// `DisableThreadLibraryCalls` equivalent. Returns `None` for an unknown base
/// and `Some(false)` for an image with static TLS, as Windows does.
pub fn disable_thread_calls(base: usize) -> Option<bool> {
    let mut images = images();
    let mapped = images
        .iter_mut()
        .find(|mapped| mapped.image.base() == base)?;
    if mapped.image.info().tls.is_some() {
        return Some(false);
    }
    mapped.quiet = true;
    Some(true)
}

/// Windows invokes callbacks between `.CRT$XLA` and `.CRT$XLZ`; `XLAV` sorts
/// before the usual `XLB`, so ours runs before other callbacks in the EXE.
#[used]
#[unsafe(link_section = ".CRT$XLAV")]
static ON_THREAD: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) = on_thread;

unsafe extern "system" fn on_thread(_: *mut c_void, reason: u32, _: *mut c_void) {
    if reason != DLL_THREAD_ATTACH && reason != DLL_THREAD_DETACH {
        return;
    }
    if EXITING.load(Ordering::SeqCst) {
        return;
    }
    let notify: Vec<_> = images()
        .iter()
        .filter(|mapped| mapped.attached)
        .map(|mapped| (mapped.image.clone(), !mapped.quiet))
        .collect();
    if notify.is_empty() {
        return;
    }

    // Rust initializes its per-thread state after this callback. Title code
    // called here may ask for the current thread, so restore the pristine host
    // TLS block before Rust continues setting the thread up.
    let saved = (reason == DLL_THREAD_ATTACH && started_by_rust()).then(OwnTls::save);
    let notify_one = |(image, dll_main): &(Arc<LoadedImage>, bool)| {
        // SAFETY: attached images have their imports bound.
        unsafe { image.notify(reason, *dll_main, std::ptr::null_mut()) };
    };
    if reason == DLL_THREAD_ATTACH {
        notify.iter().for_each(notify_one);
    } else {
        notify.iter().rev().for_each(notify_one);
    }
    if let Some(saved) = saved {
        saved.restore();
    }
}

struct OwnTls {
    block: *mut u8,
    saved: Vec<u8>,
}

#[repr(C)]
struct TlsDirectory {
    start: usize,
    end: usize,
    index: *const u32,
    callbacks: usize,
    zero_fill: u32,
    characteristics: u32,
}

unsafe extern "C" {
    static _tls_used: TlsDirectory;
}

impl OwnTls {
    fn save() -> Self {
        let array: *const *mut u8;
        // SAFETY: reads TEB.ThreadLocalStoragePointer; our directory is the
        // host image's, and Windows initialized its block before callbacks.
        let (block, len) = unsafe {
            std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly));
            let directory = &raw const _tls_used;
            let block = *array.add((*directory).index.read() as usize);
            let len = (*directory).end - (*directory).start + (*directory).zero_fill as usize;
            (block, len)
        };
        // SAFETY: the block is `len` live bytes for this thread's lifetime.
        let saved = unsafe { std::slice::from_raw_parts(block, len) }.to_vec();
        Self { block, saved }
    }

    fn restore(self) {
        // SAFETY: same block and thread; no reference to it is held elsewhere.
        unsafe { std::ptr::copy_nonoverlapping(self.saved.as_ptr(), self.block, self.saved.len()) };
    }
}

fn started_by_rust() -> bool {
    // SAFETY: the calling thread's pseudo handle.
    starts_in(
        unsafe { windows_sys::Win32::System::Threading::GetCurrentThread() },
        c"",
    )
}

/// Whether a thread's start routine lies in `module` (empty means our EXE).
fn starts_in(thread: windows_sys::Win32::Foundation::HANDLE, module: &std::ffi::CStr) -> bool {
    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationThread, ThreadQuerySetWin32StartAddress,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleA, GetModuleHandleExW,
    };

    let mut start = 0usize;
    // SAFETY: writes one pointer-sized start address.
    let status = unsafe {
        NtQueryInformationThread(
            thread,
            ThreadQuerySetWin32StartAddress,
            (&raw mut start).cast(),
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        )
    };
    let mut found: *mut c_void = std::ptr::null_mut();
    let name = if module.is_empty() {
        std::ptr::null()
    } else {
        module.as_ptr().cast()
    };
    // SAFETY: looks up the module containing an address without taking a reference.
    status == 0
        && unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                start as *const u16,
                &mut found,
            )
        } != 0
        // SAFETY: module handle by name (or our EXE's); no reference is taken.
        && found == unsafe { GetModuleHandleA(name) }
}
