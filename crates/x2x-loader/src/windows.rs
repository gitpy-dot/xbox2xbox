//! Windows mapping, import binding and title entry startup.
//!
//! Adapted from VIctory-7900XTX's `victory-loader/src/windows.rs` under
//! GPL-3.0-or-later. Resolution order is runtime override, caller-approved
//! host DLL, title-shipped DLL, generated unimplemented-import stub.

use std::collections::HashSet;
use std::ffi::{CString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use x2x_pe::{ImageInfo, ImportSymbol};

use crate::thunks::{ImportSite, ThunkBlock, UnimplementedPolicy};
use crate::{
    DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH, ImportResolver, PreparedImage, Provenance, Resolution,
};

/// A title image mapped into this process. Clones name the same mapping and do
/// not own an additional module reference; unload it only once.
#[derive(Debug, Clone)]
pub struct LoadedImage {
    module: HMODULE,
    path: PathBuf,
    info: ImageInfo,
}

// SAFETY: HMODULE is a process-wide module base address usable from any thread.
unsafe impl Send for LoadedImage {}
// SAFETY: the handle and parsed metadata have no interior mutability.
unsafe impl Sync for LoadedImage {}

/// One import that received a generated stub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingImport {
    pub dll: String,
    pub symbol: String,
}

/// Counts and missing names produced by [`LoadedImage::bind_imports`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct BindReport {
    pub hle: usize,
    pub host: usize,
    pub title: usize,
    pub missing: Vec<MissingImport>,
}

/// Host DLLs the caller permits the title to use.
///
/// Implementations must refuse console-only DLLs. A blanket implementation
/// lets a CLI pass a closure without introducing another wrapper type.
pub trait HostPolicy {
    fn permits(&self, dll: &str) -> bool;
}

impl<F> HostPolicy for F
where
    F: Fn(&str) -> bool,
{
    fn permits(&self, dll: &str) -> bool {
        self(dll)
    }
}

/// Writes the prepared copy outside the repository and maps it without running
/// title code. Imports are bound later, after title DLLs have been mapped.
pub fn load(prepared: &PreparedImage, dir: &Path) -> Result<LoadedImage> {
    x2x_core::ensure_outside_repo(dir)?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(prepared.file_name());
    crate::publish::write_if_changed(&path, &prepared.bytes)
        .with_context(|| format!("publishing {}", path.display()))?;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated. The prepared image has no entry point,
    // no normal imports and no TLS callbacks, so mapping runs no title code.
    let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if module.is_null() {
        bail!(
            "LoadLibraryExW({}) failed: {}{}",
            path.display(),
            std::io::Error::last_os_error(),
            if prepared.info.has_relocations {
                ""
            } else {
                " (image has no relocations; its preferred base may be taken)"
            }
        );
    }
    let loaded = LoadedImage {
        module,
        path,
        info: prepared.info.clone(),
    };

    // DLLs already use their loader-assigned TLS index. Executables may have
    // compiled direct slot-zero accesses and need the generic TLS redirect.
    if !loaded.info.is_dll() {
        // SAFETY: just mapped, and no title code has run.
        if let Err(error) = unsafe { crate::tls::redirect(loaded.base(), &loaded.info) } {
            // SAFETY: mapping succeeded but setup failed; no title code ran and
            // no caller has received this handle.
            unsafe { FreeLibrary(loaded.module) };
            return Err(error).context("redirecting static TLS");
        }
    }

    tracing::info!(
        base = format_args!("{:#x}", loaded.base()),
        preferred = format_args!("{:#x}", loaded.info.image_base),
        path = %loaded.path.display(),
        "image mapped"
    );
    crate::threads::mapped(&loaded);
    Ok(loaded)
}

/// Maps wanted DLLs shipped in `title_dir`, directly imported by `main` or by
/// each other, in dependency-first order. Imports are not bound here.
pub fn load_title_dlls(
    main: &ImageInfo,
    title_dir: &Path,
    cache_dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    map_imports(
        main,
        (title_dir, cache_dir),
        wanted,
        &mut HashSet::new(),
        &mut loaded,
    )?;
    Ok(loaded)
}

/// Maps one title-shipped DLL and its wanted dependencies. Returns an empty
/// list when `wanted` refuses the name or `title_dir` has no such file.
pub fn load_title_dll(
    name: &str,
    title_dir: &Path,
    cache_dir: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, LoadedImage)>> {
    let mut loaded = Vec::new();
    map_dll(
        name,
        (title_dir, cache_dir),
        wanted,
        &mut HashSet::new(),
        &mut loaded,
    )?;
    Ok(loaded)
}

fn map_imports(
    info: &ImageInfo,
    dirs: (&Path, &Path),
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    for module in info.imports.iter().chain(&info.delay_imports) {
        map_dll(&module.dll, dirs, wanted, seen, loaded)?;
    }
    Ok(())
}

fn map_dll(
    name: &str,
    dirs: (&Path, &Path),
    wanted: &dyn Fn(&str) -> bool,
    seen: &mut HashSet<String>,
    loaded: &mut Vec<(String, LoadedImage)>,
) -> Result<()> {
    let name = dll_file_name(name)?;
    let path = dirs.0.join(&name);
    if !seen.insert(name.clone()) || !wanted(&name) || !path.is_file() {
        return Ok(());
    }
    let original = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    let prepared =
        crate::prepare(&original).with_context(|| format!("preparing {}", path.display()))?;
    let image = load(&prepared, dirs.1).with_context(|| format!("loading {}", path.display()))?;
    map_imports(&image.info, dirs, wanted, seen, loaded)?;
    loaded.push((name, image));
    Ok(())
}

fn dll_file_name(name: &str) -> Result<String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
        bail!("invalid DLL name {name:?} in title import");
    }
    Ok(name.to_ascii_lowercase())
}

/// Resolves one import in the required order. This is public so a CLI can use
/// exactly the same policy without depending on `x2x-hle`.
pub fn resolve_import(
    resolver: &dyn ImportResolver,
    host_policy: &dyn HostPolicy,
    title_dlls: &[(String, LoadedImage)],
    dll: &str,
    symbol: &ImportSymbol,
) -> Resolution {
    match resolver.resolve(dll, symbol) {
        Resolution::Found {
            address,
            provenance,
        } if address != 0 => {
            return Resolution::Found {
                address,
                provenance,
            };
        }
        _ => {}
    }

    if host_policy.permits(dll)
        && let Some(address) = host_export(dll, symbol)
    {
        return Resolution::Found {
            address,
            provenance: Provenance::Host,
        };
    }

    title_dlls
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(dll))
        .and_then(|(_, image)| image.export_symbol(symbol))
        .filter(|&address| address != 0)
        .map_or(Resolution::Missing, |address| Resolution::Found {
            address,
            provenance: Provenance::Title,
        })
}

fn host_export(dll: &str, symbol: &ImportSymbol) -> Option<usize> {
    // Never turn a path-like import into a host load. HostPolicy remains the
    // authority on which simple DLL names are allowed.
    if dll.contains(['/', '\\', ':', '\0']) {
        return None;
    }
    let wide: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name. Default search
    // directories avoid loading an arbitrary DLL from the current working
    // directory. The module reference intentionally lasts for the process lifetime.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    };
    if module.is_null() {
        return None;
    }
    match symbol {
        ImportSymbol::Name { name, .. } => {
            let name = CString::new(name.as_str()).ok()?;
            // SAFETY: valid module handle and NUL-terminated export name.
            unsafe { GetProcAddress(module, name.as_ptr().cast()) }
                .map(|function| function as usize)
        }
        ImportSymbol::Ordinal(ordinal) => {
            // SAFETY: valid module handle; the ordinal uses MAKEINTRESOURCE form.
            unsafe { GetProcAddress(module, *ordinal as usize as *const u8) }
                .map(|function| function as usize)
        }
    }
}

impl LoadedImage {
    pub fn base(&self) -> usize {
        self.module as usize
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Metadata parsed from the original, unprepared image.
    pub fn info(&self) -> &ImageInfo {
        &self.info
    }

    /// Address of an export by name.
    pub fn export(&self, name: &str) -> Option<usize> {
        let name = CString::new(name).ok()?;
        // SAFETY: valid module handle and NUL-terminated export name.
        unsafe { GetProcAddress(self.module, name.as_ptr().cast()) }
            .map(|function| function as usize)
    }

    /// Address of an export by name or ordinal.
    pub fn export_symbol(&self, symbol: &ImportSymbol) -> Option<usize> {
        match symbol {
            ImportSymbol::Name { name, .. } => self.export(name),
            ImportSymbol::Ordinal(ordinal) => {
                // SAFETY: valid module handle; the ordinal uses MAKEINTRESOURCE form.
                unsafe { GetProcAddress(self.module, *ordinal as usize as *const u8) }
                    .map(|function| function as usize)
            }
        }
    }

    /// Fills every normal and delay-import IAT slot.
    ///
    /// Delay imports are bound eagerly so the title's delay-load helper never
    /// asks the host to resolve a console DLL. Unresolved imports receive a
    /// generated stub behaving according to `policy`.
    pub fn bind_imports(
        &self,
        resolver: &dyn ImportResolver,
        host_policy: &dyn HostPolicy,
        title_dlls: &[(String, LoadedImage)],
        policy: UnimplementedPolicy,
    ) -> Result<BindReport> {
        let mut report = BindReport::default();
        let mut slots = Vec::new();
        let mut unresolved = Vec::new();

        for module in self.info.imports.iter().chain(&self.info.delay_imports) {
            for entry in &module.entries {
                match resolve_import(
                    resolver,
                    host_policy,
                    title_dlls,
                    &module.dll,
                    &entry.symbol,
                ) {
                    Resolution::Found {
                        address,
                        provenance,
                    } => {
                        match provenance {
                            Provenance::Hle => report.hle += 1,
                            Provenance::Host => report.host += 1,
                            Provenance::Title => report.title += 1,
                        }
                        slots.push((entry.iat_slot_rva, address));
                    }
                    Resolution::Missing => {
                        unresolved.push((entry.iat_slot_rva, &module.dll, &entry.symbol));
                    }
                }
            }
        }

        if !unresolved.is_empty() {
            let mut block = ThunkBlock::new(unresolved.len())?;
            for (slot, dll, symbol) in unresolved {
                let symbol = match symbol {
                    ImportSymbol::Name { name, .. } => name.clone(),
                    ImportSymbol::Ordinal(ordinal) => format!("#{ordinal}"),
                };
                let site: &'static ImportSite = Box::leak(Box::new(ImportSite::new(
                    dll.clone(),
                    symbol.clone(),
                    policy,
                )));
                slots.push((slot, block.emit(site)?));
                report.missing.push(MissingImport {
                    dll: dll.clone(),
                    symbol,
                });
            }
            block.seal()?;
        }

        self.write_slots(&slots)?;
        tracing::info!(
            hle = report.hle,
            host = report.host,
            title = report.title,
            missing = report.missing.len(),
            "imports bound"
        );
        Ok(report)
    }

    /// Protects and restores each slot separately; delay-import tables may be
    /// in sections with different protection from normal IAT slots.
    fn write_slots(&self, slots: &[(u32, usize)]) -> Result<()> {
        for &(rva, address) in slots {
            let offset = rva as usize;
            let end = offset
                .checked_add(size_of_val(&address))
                .filter(|&end| end <= self.info.size_of_image as usize)
                .ok_or_else(|| anyhow::anyhow!("IAT slot {rva:#x} is outside the image"))?;
            let slot = self
                .base()
                .checked_add(offset)
                .ok_or_else(|| anyhow::anyhow!("IAT slot {rva:#x} overflows"))?
                as *mut u64;
            debug_assert!(end <= self.info.size_of_image as usize);
            let mut old = 0;
            // SAFETY: the PE parser only yields slots inside the mapped image.
            if unsafe { VirtualProtect(slot as *const c_void, 8, PAGE_READWRITE, &mut old) } == 0 {
                bail!(
                    "VirtualProtect(IAT slot {rva:#x}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
            // SAFETY: the slot is in the image, writable and 8-byte aligned.
            unsafe { slot.write_volatile(address as u64) };
            let mut ignored = 0;
            // SAFETY: restores the protection changed above.
            if unsafe { VirtualProtect(slot as *const c_void, 8, old, &mut ignored) } == 0 {
                bail!(
                    "VirtualProtect(restore IAT slot {rva:#x}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
        Ok(())
    }

    /// Calls the original TLS callbacks with `reason`.
    ///
    /// # Safety
    /// Runs title code. Imports must already be bound.
    pub unsafe fn run_tls_callbacks(&self, reason: u32) {
        // SAFETY: forwarded from the caller.
        unsafe { self.tls_callbacks(reason, std::ptr::null_mut()) };
    }

    unsafe fn tls_callbacks(&self, reason: u32, reserved: *mut c_void) {
        let Some(tls) = &self.info.tls else {
            return;
        };
        for &rva in &tls.callback_rvas {
            type TlsCallback = unsafe extern "system" fn(*mut c_void, u32, *mut c_void);
            // SAFETY: the RVA came from the original image's TLS directory.
            let callback: TlsCallback = unsafe { std::mem::transmute(self.base() + rva as usize) };
            // SAFETY: the caller guarantees imports are bound.
            unsafe { callback(self.module, reason, reserved) };
        }
    }

    /// Runs `DLL_PROCESS_ATTACH`: TLS callbacks, then `DllMain` for a DLL.
    ///
    /// # Safety
    /// Runs title code. Imports must be bound and dependencies attached first.
    pub unsafe fn attach(&self) -> Result<()> {
        // SAFETY: forwarded from the caller.
        if unsafe { self.notify(DLL_PROCESS_ATTACH, true, std::ptr::null_mut()) } == Some(0) {
            bail!("DllMain returned FALSE");
        }
        crate::threads::attached(self.base());
        Ok(())
    }

    /// Runs `DLL_PROCESS_DETACH` and stops thread notifications.
    ///
    /// # Safety
    /// Runs title code. The image must be attached and no other thread may use it.
    pub unsafe fn detach(&self) {
        crate::threads::detached(self.base());
        // SAFETY: forwarded from the caller.
        unsafe { self.notify(DLL_PROCESS_DETACH, true, std::ptr::null_mut()) };
    }

    /// Runs TLS callbacks and, when requested and applicable, `DllMain`.
    ///
    /// # Safety
    /// Runs title code. Imports must be bound.
    pub(crate) unsafe fn notify(
        &self,
        reason: u32,
        dll_main: bool,
        reserved: *mut c_void,
    ) -> Option<i32> {
        // SAFETY: forwarded from the caller.
        unsafe { self.tls_callbacks(reason, reserved) };
        if !dll_main || !self.info.is_dll() || self.info.entry_rva == 0 {
            return None;
        }
        type DllMain = unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> i32;
        // SAFETY: the entry RVA came from the original image header.
        let main: DllMain =
            unsafe { std::mem::transmute(self.base() + self.info.entry_rva as usize) };
        // SAFETY: forwarded from the caller.
        Some(unsafe { main(self.module, reason, reserved) })
    }

    /// Attaches title DLLs and starts the original entry point on a new thread
    /// whose stack reserve is at least the image header's value (and 1 MiB).
    ///
    /// # Safety
    /// Runs title code. Imports of the image and every DLL must already be bound.
    pub unsafe fn spawn_main(
        self: Arc<Self>,
        dlls: Vec<(String, LoadedImage)>,
    ) -> Result<std::thread::JoinHandle<Result<u32>>> {
        if self.info.entry_rva == 0 {
            bail!("image has no entry point");
        }
        let stack = usize::try_from(self.info.stack_reserve)
            .unwrap_or(usize::MAX)
            .max(1 << 20);
        std::thread::Builder::new()
            .name("title-main".into())
            .stack_size(stack)
            .spawn(move || {
                for (name, dll) in &dlls {
                    // SAFETY: forwarded from the caller of `spawn_main`.
                    unsafe { dll.attach() }.with_context(|| format!("attaching {name}"))?;
                }
                // SAFETY: forwarded from the caller of `spawn_main`.
                unsafe { self.run_tls_callbacks(DLL_PROCESS_ATTACH) };
                crate::threads::attached(self.base());
                type Entry = unsafe extern "system" fn(*mut c_void) -> u32;
                // SAFETY: the entry RVA came from the original image header.
                let entry: Entry =
                    unsafe { std::mem::transmute(self.base() + self.info.entry_rva as usize) };
                // SAFETY: forwarded from the caller of `spawn_main`.
                Ok(unsafe { entry(std::ptr::null_mut()) })
            })
            .context("spawning title main thread")
    }

    /// Unmaps the image.
    ///
    /// # Safety
    /// No title code may run later and no pointer into the image may be used.
    pub unsafe fn unload(self) {
        crate::threads::unmapped(self.base());
        // SAFETY: guaranteed by the caller.
        unsafe { FreeLibrary(self.module) };
    }
}
