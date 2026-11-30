//! Minimal ABI-compatible Win32 declarations used by the phase-2 HLE.
//!
//! The frozen workspace lockfile does not yet contain `windows-sys`. This
//! module deliberately declares only the calls and layouts used here rather
//! than adding a new dependency during this phase. API-set entry points are
//! resolved from System32 at run time; core calls link directly to kernel32,
//! user32, bcrypt, or psapi. No host input, output, or asset policy lives in
//! this facade.

#![allow(non_snake_case)]
#![allow(non_camel_case_types, non_upper_case_globals)]
#![allow(clippy::too_many_arguments)]
#![allow(dead_code)]

pub mod core {
    use std::ffi::{c_char, c_ushort};

    pub type BOOL = i32;
    pub type PSTR = *mut c_char;
    pub type PWSTR = *mut c_ushort;
    pub type PCSTR = *const c_char;
    pub type PCWSTR = *const c_ushort;
    pub const TRUE: BOOL = 1;
    pub const FALSE: BOOL = 0;

    /// ASCII wide-string literal used for window class and property names.
    /// The HLE's literals are ASCII; non-ASCII call sites must build a UTF-16
    /// buffer explicitly.
    #[macro_export]
    macro_rules! w {
        ($value:literal) => {{
            const INPUT: &[u8] = concat!($value, "\0").as_bytes();
            const LENGTH: usize = INPUT.len();
            const VALUE: [u16; LENGTH] = {
                let mut value = [0u16; LENGTH];
                let mut index = 0;
                while index < LENGTH {
                    value[index] = INPUT[index] as u16;
                    index += 1;
                }
                value
            };
            VALUE.as_ptr()
        }};
    }
}

pub mod Win32 {
    pub mod Foundation {
        use std::ffi::c_void;

        pub type BOOL = super::super::core::BOOL;
        pub type HANDLE = *mut c_void;
        pub type HWND = *mut c_void;
        pub type HINSTANCE = *mut c_void;
        pub type HMODULE = *mut c_void;
        pub type HICON = *mut c_void;
        pub type HCURSOR = *mut c_void;
        pub type HBRUSH = *mut c_void;
        pub type HMENU = *mut c_void;
        pub type WPARAM = usize;
        pub type LPARAM = isize;
        pub type LRESULT = isize;
        pub type FARPROC = Option<unsafe extern "system" fn() -> isize>;
        pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as *mut c_void;
        pub const ERROR_NOACCESS: u32 = 998;
        pub const ERROR_IO_PENDING: u32 = 997;
        pub const ERROR_COMMITMENT_LIMIT: u32 = 1455;
        pub const ERROR_NOT_SUPPORTED: u32 = 50;
        pub const DUPLICATE_SAME_ACCESS: u32 = 2;

        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub struct RECT {
            pub left: i32,
            pub top: i32,
            pub right: i32,
            pub bottom: i32,
        }

        unsafe extern "system" {
            #[link_name = "GetLastError"]
            pub fn GetLastError() -> u32;
            #[link_name = "SetLastError"]
            pub fn SetLastError(error: u32);
            #[link_name = "CloseHandle"]
            pub fn CloseHandle(handle: HANDLE) -> BOOL;
            #[link_name = "DuplicateHandle"]
            pub fn DuplicateHandle(
                source_process: HANDLE,
                source: HANDLE,
                target_process: HANDLE,
                target: *mut HANDLE,
                desired_access: u32,
                inherit_handle: BOOL,
                options: u32,
            ) -> BOOL;
            #[link_name = "FreeLibrary"]
            pub fn FreeLibrary(module: HMODULE) -> BOOL;
        }
    }

    pub mod Globalization {
        pub const CP_ACP: u32 = 0;
        unsafe extern "system" {
            #[link_name = "MultiByteToWideChar"]
            pub fn MultiByteToWideChar(
                code_page: u32,
                flags: u32,
                input: super::super::core::PCSTR,
                input_size: i32,
                output: *mut u16,
                output_size: i32,
            ) -> i32;
        }
    }

    pub mod Media {
        #[link(name = "winmm")]
        unsafe extern "system" {
            #[link_name = "timeBeginPeriod"]
            pub fn timeBeginPeriod(period: u32) -> u32;
            #[link_name = "timeEndPeriod"]
            pub fn timeEndPeriod(period: u32) -> u32;
        }
    }

    pub mod Security {
        pub mod Cryptography {
            use std::ffi::c_void;
            pub type BCRYPT_ALG_HANDLE = *mut c_void;
            pub const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
            #[link(name = "bcrypt")]
            unsafe extern "system" {
                #[link_name = "BCryptGenRandom"]
                pub fn BCryptGenRandom(
                    algorithm: BCRYPT_ALG_HANDLE,
                    buffer: *mut u8,
                    length: u32,
                    flags: u32,
                ) -> i32;
            }
        }
    }

    pub mod Storage {
        pub mod FileSystem {
            use std::ffi::c_void;
            pub const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            unsafe extern "system" {
                #[link_name = "GetLogicalDrives"]
                pub fn GetLogicalDrives() -> u32;
                #[link_name = "GetDiskFreeSpaceExW"]
                pub fn GetDiskFreeSpaceExW(
                    directory: *const u16,
                    available: *mut u64,
                    total: *mut u64,
                    free: *mut u64,
                ) -> super::super::super::core::BOOL;
            }
            /// Opens a file through the host API.
            ///
            /// # Safety
            /// `path` must be a valid NUL-terminated UTF-16 path and all
            /// pointer arguments must be null or valid for the call.
            pub unsafe fn CreateFileW(
                path: *const u16,
                access: u32,
                share: u32,
                attributes: *const c_void,
                creation: u32,
                flags: u32,
                template: *mut c_void,
            ) -> *mut c_void {
                use crate::windows_sys::Win32::System::LibraryLoader::system_function;
                type Function = unsafe extern "system" fn(
                    *const u16,
                    u32,
                    u32,
                    *const c_void,
                    u32,
                    u32,
                    *mut c_void,
                ) -> *mut c_void;
                // SAFETY: caller supplies a valid NUL-terminated path and attributes.
                unsafe {
                    system_function("kernel32.dll", c"CreateFileW").map_or(
                        std::ptr::null_mut(),
                        |function| {
                            std::mem::transmute::<usize, Function>(function)(
                                path, access, share, attributes, creation, flags, template,
                            )
                        },
                    )
                }
            }
        }
    }

    pub mod System {
        pub mod Diagnostics {
            pub mod Debug {
                use std::ffi::c_void;
                pub type LPTOP_LEVEL_EXCEPTION_FILTER = Option<
                    unsafe extern "system" fn(
                        *mut c_void,
                    )
                        -> super::super::super::super::core::BOOL,
                >;
                unsafe extern "system" {
                    #[link_name = "SetUnhandledExceptionFilter"]
                    pub fn SetUnhandledExceptionFilter(
                        filter: LPTOP_LEVEL_EXCEPTION_FILTER,
                    ) -> LPTOP_LEVEL_EXCEPTION_FILTER;
                    #[link_name = "RtlCaptureStackBackTrace"]
                    pub fn RtlCaptureStackBackTrace(
                        skip: u32,
                        count: u32,
                        capture: *mut *mut c_void,
                        captured: *mut u32,
                    ) -> u16;
                }
            }
        }

        pub mod LibraryLoader {
            use std::ffi::c_void;
            use std::sync::{Mutex, OnceLock};

            use crate::windows_sys::Win32::Foundation::{BOOL, HMODULE};
            use crate::windows_sys::core::{PCSTR, PCWSTR};

            pub const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
            unsafe extern "system" {
                #[link_name = "LoadLibraryExA"]
                pub fn LoadLibraryExA(name: PCSTR, file: *mut c_void, flags: u32) -> HMODULE;
                #[link_name = "LoadLibraryExW"]
                pub fn LoadLibraryExW(name: PCWSTR, file: *mut c_void, flags: u32) -> HMODULE;
                #[link_name = "GetModuleHandleA"]
                pub fn GetModuleHandleA(name: PCSTR) -> HMODULE;
                #[link_name = "GetModuleHandleW"]
                pub fn GetModuleHandleW(name: PCWSTR) -> HMODULE;
                #[link_name = "DisableThreadLibraryCalls"]
                pub fn DisableThreadLibraryCalls(module: HMODULE) -> BOOL;
                #[link_name = "GetModuleFileNameA"]
                pub fn GetModuleFileNameA(module: HMODULE, output: *mut u8, size: u32) -> u32;
                #[link_name = "GetModuleFileNameW"]
                pub fn GetModuleFileNameW(module: HMODULE, output: *mut u16, size: u32) -> u32;
                #[link_name = "GetProcAddress"]
                pub fn GetProcAddress(
                    module: HMODULE,
                    name: PCSTR,
                ) -> crate::windows_sys::Win32::Foundation::FARPROC;
            }

            /// Resolves an API-set export from its System32 implementation.
            pub(crate) fn system_function(dll: &str, name: &std::ffi::CStr) -> Option<usize> {
                static MODULES: OnceLock<MutexModules> = OnceLock::new();
                MODULES.get_or_init(MutexModules::default).get(dll, name)
            }

            struct MutexModules(Mutex<std::collections::HashMap<String, usize>>);
            impl Default for MutexModules {
                fn default() -> Self {
                    Self(Mutex::new(std::collections::HashMap::new()))
                }
            }
            impl MutexModules {
                fn get(&self, dll: &str, name: &std::ffi::CStr) -> Option<usize> {
                    let dll = std::ffi::CString::new(dll).ok()?;
                    let mut modules = self.0.lock().unwrap_or_else(|error| error.into_inner());
                    let module = *modules
                        .entry(dll.to_string_lossy().into_owned())
                        .or_insert_with(|| {
                            // SAFETY: NUL-terminated System32-only module name.
                            unsafe {
                                LoadLibraryExA(
                                    dll.as_ptr().cast(),
                                    std::ptr::null_mut(),
                                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                                ) as usize
                            }
                        });
                    if module == 0 {
                        return None;
                    }
                    // SAFETY: module is loaded and remains cached; name is NUL-terminated.
                    unsafe { GetProcAddress(module as HMODULE, name.as_ptr().cast()) }
                        .map(|function| function as usize)
                }
            }
        }

        pub mod Memory {
            use std::ffi::c_void;

            use crate::windows_sys::Win32::Foundation::HANDLE;
            use crate::windows_sys::Win32::System::LibraryLoader::system_function;
            use crate::windows_sys::core::BOOL;

            pub const MEM_COMMIT: u32 = 0x0000_1000;
            pub const MEM_RESERVE: u32 = 0x0000_2000;
            pub const MEM_REPLACE_PLACEHOLDER: u32 = 0x0000_4000;
            pub const MEM_RESERVE_PLACEHOLDER: u32 = 0x0004_0000;
            pub const MEM_RESET: u32 = 0x0008_0000;
            pub const MEM_TOP_DOWN: u32 = 0x0010_0000;
            pub const MEM_WRITE_WATCH: u32 = 0x0020_0000;
            pub const MEM_PHYSICAL: u32 = 0x0040_0000;
            pub const MEM_RESET_UNDO: u32 = 0x0100_0000;
            pub const MEM_LARGE_PAGES: u32 = 0x2000_0000;
            pub const MEM_DECOMMIT: u32 = 0x0000_4000;
            pub const MEM_RELEASE: u32 = 0x0000_8000;
            pub const MEM_FREE: u32 = 0x0001_0000;
            pub const MEM_PRESERVE_PLACEHOLDER: u32 = 0x0000_0002;
            pub const MEM_COALESCE_PLACEHOLDERS: u32 = 0x0000_0001;
            pub const PAGE_NOACCESS: u32 = 0x01;
            pub const PAGE_READONLY: u32 = 0x02;
            pub const PAGE_READWRITE: u32 = 0x04;
            pub const PAGE_WRITECOPY: u32 = 0x08;
            pub const PAGE_EXECUTE: u32 = 0x10;
            pub const PAGE_EXECUTE_READ: u32 = 0x20;
            pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
            pub const PAGE_GUARD: u32 = 0x100;
            pub const PAGE_NOCACHE: u32 = 0x200;
            pub const PAGE_WRITECOMBINE: u32 = 0x400;
            pub const SEC_COMMIT: u32 = 0x0800_0000;
            pub const SEC_RESERVE: u32 = 0x0400_0000;
            pub const SEC_LARGE_PAGES: u32 = 0x8000_0000;
            pub const FILE_MAP_WRITE: u32 = 0x0000_0002;
            pub const FILE_MAP_READ: u32 = 0x0000_0004;
            pub const MemExtendedParameterAddressRequirements: usize = 1;

            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct MEMORY_BASIC_INFORMATION {
                pub BaseAddress: *mut c_void,
                pub AllocationBase: *mut c_void,
                pub AllocationProtect: u32,
                pub PartitionId: u16,
                pub RegionSize: usize,
                pub State: u32,
                pub Protect: u32,
                pub Type: u32,
            }

            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct MEMORY_MAPPED_VIEW_ADDRESS {
                pub Value: *mut c_void,
            }

            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct MEM_ADDRESS_REQUIREMENTS {
                pub LowestStartingAddress: *mut c_void,
                pub HighestEndingAddress: *mut c_void,
                pub Alignment: usize,
            }

            #[repr(C)]
            #[derive(Clone, Copy)]
            pub struct MEM_EXTENDED_PARAMETER_0 {
                pub _bitfield: u64,
            }

            #[repr(C)]
            #[derive(Clone, Copy)]
            pub union MEM_EXTENDED_PARAMETER_1 {
                pub ULong64: u64,
                pub Pointer: *mut c_void,
                pub Size: usize,
                pub Handle: HANDLE,
                pub ULong: u32,
            }

            #[repr(C)]
            #[derive(Clone, Copy)]
            pub struct MEM_EXTENDED_PARAMETER {
                pub Anonymous1: MEM_EXTENDED_PARAMETER_0,
                pub Anonymous2: MEM_EXTENDED_PARAMETER_1,
            }

            impl Default for MEM_EXTENDED_PARAMETER_1 {
                fn default() -> Self {
                    // SAFETY: all union fields permit an all-zero representation.
                    unsafe { std::mem::zeroed() }
                }
            }
            impl Default for MEM_EXTENDED_PARAMETER {
                fn default() -> Self {
                    Self {
                        Anonymous1: MEM_EXTENDED_PARAMETER_0 { _bitfield: 0 },
                        Anonymous2: MEM_EXTENDED_PARAMETER_1::default(),
                    }
                }
            }

            unsafe extern "system" {
                #[link_name = "CreateFileMappingW"]
                pub fn CreateFileMappingW(
                    file: HANDLE,
                    attributes: *const c_void,
                    protect: u32,
                    maximum_high: u32,
                    maximum_low: u32,
                    name: *const u16,
                ) -> HANDLE;
                #[link_name = "MapViewOfFile"]
                pub fn MapViewOfFile(
                    mapping: HANDLE,
                    access: u32,
                    offset_high: u32,
                    offset_low: u32,
                    bytes: usize,
                ) -> MEMORY_MAPPED_VIEW_ADDRESS;
                #[link_name = "UnmapViewOfFile"]
                pub fn UnmapViewOfFile(address: MEMORY_MAPPED_VIEW_ADDRESS) -> BOOL;
                #[link_name = "VirtualAlloc"]
                pub fn VirtualAlloc(
                    address: *const c_void,
                    size: usize,
                    allocation: u32,
                    protection: u32,
                ) -> *mut c_void;
                #[link_name = "VirtualFree"]
                pub fn VirtualFree(address: *mut c_void, size: usize, free: u32) -> BOOL;
                #[link_name = "VirtualQueryEx"]
                pub fn VirtualQueryEx(
                    process: HANDLE,
                    address: *const c_void,
                    information: *mut MEMORY_BASIC_INFORMATION,
                    length: usize,
                ) -> usize;
                #[link_name = "GetWriteWatch"]
                pub fn GetWriteWatch(
                    flags: u32,
                    base: *const c_void,
                    region_size: usize,
                    addresses: *mut *mut c_void,
                    addresses_length: *mut usize,
                    granularity: *mut u32,
                ) -> u32;
            }

            /// Maps a section into a process through the host API.
            ///
            /// # Safety
            /// Handles and pointers must be valid for the requested mapping,
            /// and `parameters` must describe `count` valid entries.
            pub unsafe fn MapViewOfFile3(
                mapping: HANDLE,
                process: HANDLE,
                base: *const c_void,
                offset: u64,
                size: usize,
                allocation: u32,
                protection: u32,
                parameters: *mut MEM_EXTENDED_PARAMETER,
                count: u32,
            ) -> MEMORY_MAPPED_VIEW_ADDRESS {
                type Function = unsafe extern "system" fn(
                    HANDLE,
                    HANDLE,
                    *const c_void,
                    u64,
                    usize,
                    u32,
                    u32,
                    *mut MEM_EXTENDED_PARAMETER,
                    u32,
                )
                    -> MEMORY_MAPPED_VIEW_ADDRESS;
                // SAFETY: the caller provides valid handles and memory parameters.
                unsafe {
                    match system_function("api-ms-win-core-memory-l1-1-6", c"MapViewOfFile3") {
                        Some(function) => std::mem::transmute::<usize, Function>(function)(
                            mapping, process, base, offset, size, allocation, protection,
                            parameters, count,
                        ),
                        None => MEMORY_MAPPED_VIEW_ADDRESS::default(),
                    }
                }
            }

            /// Allocates memory in a process through the host API.
            ///
            /// # Safety
            /// Handles and pointers must be valid for the requested allocation,
            /// and `parameters` must describe `count` valid entries.
            pub unsafe fn VirtualAlloc2(
                process: HANDLE,
                base: *const c_void,
                size: usize,
                allocation: u32,
                protection: u32,
                parameters: *mut MEM_EXTENDED_PARAMETER,
                count: u32,
            ) -> *mut c_void {
                type Function = unsafe extern "system" fn(
                    HANDLE,
                    *const c_void,
                    usize,
                    u32,
                    u32,
                    *mut MEM_EXTENDED_PARAMETER,
                    u32,
                ) -> *mut c_void;
                // SAFETY: the caller provides valid handles and memory parameters.
                unsafe {
                    match system_function("api-ms-win-core-memory-l1-1-6", c"VirtualAlloc2") {
                        Some(function) => std::mem::transmute::<usize, Function>(function)(
                            process, base, size, allocation, protection, parameters, count,
                        ),
                        None => std::ptr::null_mut(),
                    }
                }
            }

            /// Unmaps a section view from a process through the host API.
            ///
            /// # Safety
            /// `process` must be a valid process handle and `base` must name a
            /// mapping owned by that process.
            pub unsafe fn UnmapViewOfFile2(
                process: HANDLE,
                base: MEMORY_MAPPED_VIEW_ADDRESS,
                flags: u32,
            ) -> BOOL {
                type Function =
                    unsafe extern "system" fn(HANDLE, MEMORY_MAPPED_VIEW_ADDRESS, u32) -> BOOL;
                // SAFETY: the caller supplies the process and a mapping it owns.
                unsafe {
                    match system_function("api-ms-win-core-memory-l1-1-6", c"UnmapViewOfFile2") {
                        Some(function) => {
                            std::mem::transmute::<usize, Function>(function)(process, base, flags)
                        }
                        None => 0,
                    }
                }
            }
        }

        pub mod Power {
            use crate::windows_sys::core::BOOL;
            use std::ffi::c_void;
            pub const POWER_REQUEST_CONTEXT_SIMPLE_STRING: u32 = 1;
            pub const POWER_REQUEST_CONTEXT_DETAILED_STRING: u32 = 2;
            pub const PowerRequestDisplayRequired: u32 = 0;
            pub const PowerRequestSystemRequired: u32 = 1;
            pub const PowerRequestAwayModeRequired: u32 = 2;

            #[repr(C)]
            #[derive(Clone, Copy, Default)]
            pub struct REASON_CONTEXT_0_0 {
                pub LocalizedReasonModule: *mut c_void,
                pub LocalizedReasonId: u32,
                pub ReasonStringCount: u32,
                pub ReasonStrings: *mut *mut u16,
            }
            #[repr(C)]
            #[derive(Clone, Copy)]
            pub union REASON_CONTEXT_0 {
                pub Detailed: REASON_CONTEXT_0_0,
                pub SimpleReasonString: *mut u16,
            }
            impl Default for REASON_CONTEXT_0 {
                fn default() -> Self {
                    // SAFETY: every field permits an all-zero representation.
                    unsafe { std::mem::zeroed() }
                }
            }
            #[repr(C)]
            #[derive(Clone, Copy, Default)]
            pub struct REASON_CONTEXT {
                pub Version: u32,
                pub Flags: u32,
                pub Reason: REASON_CONTEXT_0,
            }

            unsafe extern "system" {
                #[link_name = "PowerCreateRequest"]
                pub fn PowerCreateRequest(
                    reason: *const super::Threading::REASON_CONTEXT,
                ) -> *mut c_void;
                #[link_name = "PowerSetRequest"]
                pub fn PowerSetRequest(request: *mut c_void, request_type: u32) -> BOOL;
                #[link_name = "PowerClearRequest"]
                pub fn PowerClearRequest(request: *mut c_void, request_type: u32) -> BOOL;
            }
        }

        pub mod ProcessStatus {
            use crate::windows_sys::Win32::Foundation::HANDLE;
            use crate::windows_sys::Win32::System::LibraryLoader::system_function;
            use crate::windows_sys::core::BOOL;

            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct PERFORMANCE_INFORMATION {
                pub cb: u32,
                pub CommitTotal: usize,
                pub CommitLimit: usize,
                pub CommitPeak: usize,
                pub PhysicalTotal: usize,
                pub PhysicalAvailable: usize,
                pub SystemCache: usize,
                pub KernelTotal: usize,
                pub KernelPaged: usize,
                pub KernelNonpaged: usize,
                pub PageSize: usize,
                pub HandleCount: u32,
                pub ProcessCount: u32,
                pub ThreadCount: u32,
            }
            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct PROCESS_MEMORY_COUNTERS {
                pub cb: u32,
                pub PageFaultCount: u32,
                pub PeakWorkingSetSize: usize,
                pub WorkingSetSize: usize,
                pub QuotaPeakPagedPoolUsage: usize,
                pub QuotaPagedPoolUsage: usize,
                pub QuotaPeakNonPagedPoolUsage: usize,
                pub QuotaNonPagedPoolUsage: usize,
                pub PagefileUsage: usize,
                pub PeakPagefileUsage: usize,
            }

            #[allow(clippy::not_unsafe_ptr_arg_deref)]
            pub fn K32GetPerformanceInfo(info: *mut PERFORMANCE_INFORMATION, size: u32) -> BOOL {
                type Function =
                    unsafe extern "system" fn(*mut PERFORMANCE_INFORMATION, u32) -> BOOL;
                // SAFETY: caller owns the output structure and supplies its byte size.
                unsafe {
                    system_function("kernel32.dll", c"K32GetPerformanceInfo")
                        .map_or(0, |function| {
                            std::mem::transmute::<usize, Function>(function)(info, size)
                        })
                }
            }
            #[allow(clippy::not_unsafe_ptr_arg_deref)]
            pub fn K32GetProcessMemoryInfo(
                process: HANDLE,
                info: *mut PROCESS_MEMORY_COUNTERS,
                size: u32,
            ) -> BOOL {
                type Function =
                    unsafe extern "system" fn(HANDLE, *mut PROCESS_MEMORY_COUNTERS, u32) -> BOOL;
                // SAFETY: caller owns the output structure and supplies its byte size.
                unsafe {
                    system_function("kernel32.dll", c"K32GetProcessMemoryInfo").map_or(
                        0,
                        |function| {
                            std::mem::transmute::<usize, Function>(function)(process, info, size)
                        },
                    )
                }
            }

            #[allow(clippy::not_unsafe_ptr_arg_deref)]
            pub fn EmptyWorkingSet(process: HANDLE) -> BOOL {
                type Function = unsafe extern "system" fn(HANDLE) -> BOOL;
                // SAFETY: caller supplies a process handle accepted by PSAPI.
                unsafe {
                    system_function("psapi.dll", c"EmptyWorkingSet").map_or(0, |function| {
                        std::mem::transmute::<usize, Function>(function)(process)
                    })
                }
            }
        }

        pub mod Threading {
            use crate::windows_sys::Win32::Foundation::HANDLE;
            use crate::windows_sys::Win32::System::LibraryLoader::system_function;
            use crate::windows_sys::core::BOOL;
            use std::ffi::c_void;
            use std::sync::OnceLock;

            pub const INFINITE: u32 = u32::MAX;
            pub const WAIT_OBJECT_0: u32 = 0;
            pub const WAIT_TIMEOUT: u32 = 258;
            pub const THREAD_PRIORITY_IDLE: i32 = -15;
            pub const THREAD_PRIORITY_LOWEST: i32 = -2;
            pub const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
            pub const THREAD_PRIORITY_NORMAL: i32 = 0;
            pub const THREAD_PRIORITY_ABOVE_NORMAL: i32 = 1;
            pub const THREAD_PRIORITY_HIGHEST: i32 = 2;
            pub const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
            pub const ABOVE_NORMAL_PRIORITY_CLASS: u32 = 0x0000_8000;
            pub const POWER_REQUEST_CONTEXT_SIMPLE_STRING: u32 = 1;
            pub type LPTHREAD_START_ROUTINE = Option<unsafe extern "system" fn(*mut c_void) -> u32>;
            pub type PROCESS_INFORMATION_CLASS = i32;
            pub const ProcessPowerThrottling: PROCESS_INFORMATION_CLASS = 4;
            pub const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
            pub const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 1;
            pub const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 4;

            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct PROCESS_POWER_THROTTLING_STATE {
                pub Version: u32,
                pub ControlMask: u32,
                pub StateMask: u32,
            }
            #[repr(C)]
            #[derive(Clone, Copy, Default)]
            pub struct REASON_CONTEXT_0_0 {
                pub LocalizedReasonModule: *mut c_void,
                pub LocalizedReasonId: u32,
                pub ReasonStringCount: u32,
                pub ReasonStrings: *mut *mut u16,
            }
            #[repr(C)]
            #[derive(Clone, Copy)]
            pub union REASON_CONTEXT_0 {
                pub Detailed: REASON_CONTEXT_0_0,
                pub SimpleReasonString: *mut u16,
            }
            impl Default for REASON_CONTEXT_0 {
                fn default() -> Self {
                    // SAFETY: every field permits an all-zero representation.
                    unsafe { std::mem::zeroed() }
                }
            }
            #[repr(C)]
            #[derive(Clone, Copy, Default)]
            pub struct REASON_CONTEXT {
                pub Version: u32,
                pub Flags: u32,
                pub Reason: REASON_CONTEXT_0,
            }

            unsafe extern "system" {
                #[link_name = "GetCurrentProcess"]
                pub fn GetCurrentProcess() -> HANDLE;
                #[link_name = "GetCurrentThread"]
                pub fn GetCurrentThread() -> HANDLE;
                #[link_name = "GetThreadPriority"]
                pub fn GetThreadPriority(thread: HANDLE) -> i32;
                #[link_name = "SetThreadPriority"]
                pub fn SetThreadPriority(thread: HANDLE, priority: i32) -> BOOL;
                #[link_name = "SetPriorityClass"]
                pub fn SetPriorityClass(process: HANDLE, priority: u32) -> BOOL;
                #[link_name = "Sleep"]
                pub fn Sleep(milliseconds: u32);
                #[link_name = "WaitForSingleObject"]
                pub fn WaitForSingleObject(handle: HANDLE, milliseconds: u32) -> u32;
                #[link_name = "TerminateProcess"]
                pub fn TerminateProcess(process: HANDLE, code: u32) -> BOOL;
            }

            /// Creates a host thread through the console API-set surface.
            ///
            /// # Safety
            /// `start` and its `parameter` must remain valid until the thread
            /// exits, and all other pointers must be null or valid for the call.
            pub unsafe fn CreateThread(
                attributes: *const c_void,
                stack_size: usize,
                start: LPTHREAD_START_ROUTINE,
                parameter: *const c_void,
                flags: u32,
                thread_id: *mut u32,
            ) -> HANDLE {
                type Function = unsafe extern "system" fn(
                    *const c_void,
                    usize,
                    LPTHREAD_START_ROUTINE,
                    *const c_void,
                    u32,
                    *mut u32,
                ) -> HANDLE;
                // SAFETY: caller supplies valid thread attributes and lifetime-bound arguments.
                unsafe {
                    match system_function("api-ms-win-core-processthreads-l1-1-2", c"CreateThread")
                    {
                        Some(function) => std::mem::transmute::<usize, Function>(function)(
                            attributes, stack_size, start, parameter, flags, thread_id,
                        ),
                        None => std::ptr::null_mut(),
                    }
                }
            }

            #[allow(clippy::not_unsafe_ptr_arg_deref)]
            pub fn SetProcessInformation(
                process: HANDLE,
                class: PROCESS_INFORMATION_CLASS,
                information: *const c_void,
                size: u32,
            ) -> BOOL {
                type Function = unsafe extern "system" fn(
                    HANDLE,
                    PROCESS_INFORMATION_CLASS,
                    *const c_void,
                    u32,
                ) -> BOOL;
                static RESOLVED: OnceLock<Option<usize>> = OnceLock::new();
                // SAFETY: caller owns the information buffer for the duration of the call.
                unsafe {
                    let function = *RESOLVED.get_or_init(|| {
                        system_function(
                            "api-ms-win-core-processthreads-l1-1-2",
                            c"SetProcessInformation",
                        )
                    });
                    function.map_or(0, |function| {
                        std::mem::transmute::<usize, Function>(function)(
                            process,
                            class,
                            information,
                            size,
                        )
                    })
                }
            }
        }
    }

    pub mod UI {
        pub mod Input {
            pub mod KeyboardAndMouse {
                use crate::windows_sys::Win32::Foundation::HWND;
                unsafe extern "system" {
                    #[link_name = "SetFocus"]
                    pub fn SetFocus(window: HWND) -> HWND;
                }
            }
        }

        pub mod WindowsAndMessaging {
            use crate::windows_sys::Win32::Foundation::{
                BOOL, HANDLE, HBRUSH, HCURSOR, HICON, HINSTANCE, HMENU, HWND, LPARAM, LRESULT,
                WPARAM,
            };
            use crate::windows_sys::core::{PCSTR, PCWSTR};
            use std::ffi::c_void;

            pub type WNDPROC =
                Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>;
            pub type DLGPROC =
                Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>;

            pub const WS_OVERLAPPED: u32 = 0x0000_0000;
            pub const WS_CAPTION: u32 = 0x00c0_0000;
            pub const WS_SYSMENU: u32 = 0x0008_0000;
            pub const WS_THICKFRAME: u32 = 0x0004_0000;
            pub const WS_MINIMIZEBOX: u32 = 0x0002_0000;
            pub const WS_MAXIMIZEBOX: u32 = 0x0001_0000;
            pub const WS_POPUP: u32 = 0x8000_0000;
            pub const WS_CHILD: u32 = 0x4000_0000;
            pub const WS_VISIBLE: u32 = 0x1000_0000;
            pub const WS_DISABLED: u32 = 0x0800_0000;
            pub const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
            pub const WS_CLIPCHILDREN: u32 = 0x0200_0000;
            pub const WS_BORDER: u32 = 0x0080_0000;
            pub const WS_DLGFRAME: u32 = 0x0040_0000;
            pub const WS_TABSTOP: u32 = 0x0001_0000;
            pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
            pub const WS_EX_APPWINDOW: u32 = 0x0004_0000;
            pub const WS_EX_NOREDIRECTIONBITMAP: u32 = 0x0008_0000;
            pub const DS_MODALFRAME: u32 = 0x0000_0001;
            pub const DS_CENTER: u32 = 0x0000_0800;
            pub const DS_SETFOREGROUND: u32 = 0x0000_0200;
            pub const ES_AUTOHSCROLL: u32 = 0x0080;
            pub const BS_DEFPUSHBUTTON: u32 = 0x0001;
            pub const BS_PUSHBUTTON: u32 = 0x0000;
            pub const IDOK: i32 = 1;
            pub const IDCANCEL: i32 = 2;
            pub const CW_USEDEFAULT: i32 = i32::MIN;
            pub const WM_NCDESTROY: u32 = 0x0082;
            pub const WM_INITDIALOG: u32 = 0x0110;
            pub const WM_COMMAND: u32 = 0x0111;
            pub const WM_SYSCOMMAND: u32 = 0x0112;
            pub const WM_CLOSE: u32 = 0x0010;
            pub const WM_DESTROY: u32 = 0x0002;
            pub const WM_QUIT: u32 = 0x0012;
            pub const WM_KEYDOWN: u32 = 0x0100;
            pub const WM_KEYUP: u32 = 0x0101;
            pub const SC_CLOSE: u32 = 0xf060;
            pub const SC_KEYMENU: u32 = 0xf100;
            pub const SC_MINIMIZE: u32 = 0xf020;
            pub const SPI_GETWORKAREA: u32 = 0x0030;
            pub const GWLP_WNDPROC: i32 = -4;
            pub const GWLP_USERDATA: i32 = -21;
            pub const SW_SHOW: i32 = 5;
            pub const SW_HIDE: i32 = 0;
            pub const SWP_NOZORDER: u32 = 0x0004;
            pub const SWP_NOACTIVATE: u32 = 0x0010;

            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct MSG {
                pub hwnd: HWND,
                pub message: u32,
                pub wParam: WPARAM,
                pub lParam: LPARAM,
                pub time: u32,
                pub pt: crate::windows_sys::Win32::Foundation::RECT,
            }
            #[repr(C)]
            #[derive(Clone, Copy)]
            pub struct WNDCLASSEXW {
                pub cbSize: u32,
                pub style: u32,
                pub lpfnWndProc: WNDPROC,
                pub cbClsExtra: i32,
                pub cbWndExtra: i32,
                pub hInstance: HINSTANCE,
                pub hIcon: HICON,
                pub hCursor: HCURSOR,
                pub hbrBackground: HBRUSH,
                pub lpszMenuName: PCWSTR,
                pub lpszClassName: PCWSTR,
                pub hIconSm: HICON,
            }
            impl Default for WNDCLASSEXW {
                fn default() -> Self {
                    // SAFETY: every field has a valid zero/null representation.
                    unsafe { std::mem::zeroed() }
                }
            }
            #[repr(C)]
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct DLGTEMPLATE {
                pub style: u32,
                pub dwExtendedStyle: u32,
                pub cdit: u16,
                pub x: i16,
                pub y: i16,
                pub cx: i16,
                pub cy: i16,
            }

            unsafe extern "system" {
                #[link_name = "CreateWindowExW"]
                pub fn CreateWindowExW(
                    ex_style: u32,
                    class: PCWSTR,
                    title: PCWSTR,
                    style: u32,
                    x: i32,
                    y: i32,
                    width: i32,
                    height: i32,
                    parent: HWND,
                    menu: HMENU,
                    instance: HINSTANCE,
                    parameter: *const c_void,
                ) -> HWND;
                #[link_name = "CreateWindowExA"]
                pub fn CreateWindowExA(
                    ex_style: u32,
                    class: PCSTR,
                    title: PCSTR,
                    style: u32,
                    x: i32,
                    y: i32,
                    width: i32,
                    height: i32,
                    parent: HWND,
                    menu: HMENU,
                    instance: HINSTANCE,
                    parameter: *const c_void,
                ) -> HWND;
                #[link_name = "DefWindowProcW"]
                pub fn DefWindowProcW(
                    window: HWND,
                    message: u32,
                    wparam: WPARAM,
                    lparam: LPARAM,
                ) -> LRESULT;
                #[link_name = "CallWindowProcW"]
                pub fn CallWindowProcW(
                    procedure: WNDPROC,
                    window: HWND,
                    message: u32,
                    wparam: WPARAM,
                    lparam: LPARAM,
                ) -> LRESULT;
                #[link_name = "RegisterClassExW"]
                pub fn RegisterClassExW(class: *const WNDCLASSEXW) -> u16;
                #[link_name = "UnregisterClassW"]
                pub fn UnregisterClassW(class: PCWSTR, instance: HINSTANCE) -> BOOL;
                #[link_name = "DestroyWindow"]
                pub fn DestroyWindow(window: HWND) -> BOOL;
                #[link_name = "GetClientRect"]
                pub fn GetClientRect(
                    window: HWND,
                    rect: *mut crate::windows_sys::Win32::Foundation::RECT,
                ) -> BOOL;
                #[link_name = "SystemParametersInfoW"]
                pub fn SystemParametersInfoW(
                    action: u32,
                    parameter: u32,
                    data: *mut c_void,
                    flags: u32,
                ) -> BOOL;
                #[link_name = "SetPropW"]
                pub fn SetPropW(window: HWND, name: PCWSTR, value: HANDLE) -> BOOL;
                #[link_name = "GetPropW"]
                pub fn GetPropW(window: HWND, name: PCWSTR) -> HANDLE;
                #[link_name = "RemovePropW"]
                pub fn RemovePropW(window: HWND, name: PCWSTR) -> HANDLE;
                #[link_name = "GetWindowLongPtrW"]
                pub fn GetWindowLongPtrW(window: HWND, index: i32) -> isize;
                #[link_name = "SetWindowLongPtrW"]
                pub fn SetWindowLongPtrW(window: HWND, index: i32, value: isize) -> isize;
                #[link_name = "SetWindowTextW"]
                pub fn SetWindowTextW(window: HWND, title: PCWSTR) -> BOOL;
                #[link_name = "GetWindowTextW"]
                pub fn GetWindowTextW(window: HWND, title: *mut u16, maximum: i32) -> i32;
                #[link_name = "GetWindowTextLengthW"]
                pub fn GetWindowTextLengthW(window: HWND) -> i32;
                #[link_name = "SendMessageW"]
                pub fn SendMessageW(
                    window: HWND,
                    message: u32,
                    wparam: WPARAM,
                    lparam: LPARAM,
                ) -> LRESULT;
                #[link_name = "PostMessageW"]
                pub fn PostMessageW(
                    window: HWND,
                    message: u32,
                    wparam: WPARAM,
                    lparam: LPARAM,
                ) -> BOOL;
                #[link_name = "PostQuitMessage"]
                pub fn PostQuitMessage(code: i32);
                #[link_name = "GetMessageW"]
                pub fn GetMessageW(
                    message: *mut MSG,
                    window: HWND,
                    minimum: u32,
                    maximum: u32,
                ) -> BOOL;
                #[link_name = "TranslateMessage"]
                pub fn TranslateMessage(message: *const MSG) -> BOOL;
                #[link_name = "DispatchMessageW"]
                pub fn DispatchMessageW(message: *const MSG) -> LRESULT;
                #[link_name = "DialogBoxIndirectParamW"]
                pub fn DialogBoxIndirectParamW(
                    instance: HINSTANCE,
                    template: *const DLGTEMPLATE,
                    parent: HWND,
                    procedure: DLGPROC,
                    parameter: LPARAM,
                ) -> isize;
                #[link_name = "GetDlgItem"]
                pub fn GetDlgItem(dialog: HWND, id: i32) -> HWND;
                #[link_name = "EndDialog"]
                pub fn EndDialog(dialog: HWND, result: isize) -> BOOL;
            }
        }
    }
}
