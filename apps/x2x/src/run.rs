//! Image mapping and executable startup through the loader.
//!
//! The late-DLL loader lock and startup ordering are adapted from
//! VIctory-7900XTX's `apps/victory/src/run.rs` under GPL-3.0-or-later.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use x2x_core::config::Config;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConsoleModel {
    SeriesX,
    SeriesS,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MissingImportPolicy {
    Trap,
    Zero,
}

pub struct RunOptions {
    pub execute: bool,
    pub strict: bool,
    pub console: ConsoleModel,
    pub unimplemented: MissingImportPolicy,
    pub title_args: Vec<String>,
}

pub fn run(exe: PathBuf, options: RunOptions) -> Result<()> {
    if !exe.is_file() {
        bail!("title image does not exist: {}", exe.display());
    }
    let config = Config::load()?;
    let cache = config.cache_subdir("images")?;
    x2x_hle::runtime::set_outside_repo_check(check_outside_repo);
    x2x_hle::runtime::set_console(match options.console {
        ConsoleModel::SeriesX => x2x_hle::gpu_compat::console::Console::SeriesX,
        ConsoleModel::SeriesS => x2x_hle::gpu_compat::console::Console::SeriesS,
    });
    x2x_hle::runtime::set_title_args(options.title_args.clone());
    let mapped = map_title(&exe, &cache, options.unimplemented, options.strict)?;
    print_mapping(&exe, options.console, &mapped);
    if !options.execute {
        println!("execution: disabled");
        return Ok(());
    }
    x2x_title::check_startup_archive(&exe, mapped.build)
        .with_context(|| format!("checking startup archive for {}", exe.display()))?;

    let data = config.data_dir.clone();
    x2x_core::ensure_outside_repo(&data)?;
    std::fs::create_dir_all(&data).with_context(|| format!("creating {}", data.display()))?;
    configure_title(&exe, &data)?;
    x2x_loader::crash::log_crashes_to(data.join("crashes.log"));
    x2x_loader::crash::report_crashes();
    x2x_hle::runtime::use_console_timers();
    install_late_dll_loader(&exe, &cache, mapped.dlls.clone(), options)?;

    // SAFETY: the main image and every title DLL have had their imports bound;
    // this is the sole point at which the CLI starts title code.
    let main = unsafe { mapped.image.clone().spawn_main(mapped.dlls.clone())? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    println!("title exited with {code}");
    Ok(())
}

fn check_outside_repo(path: &Path) -> std::result::Result<(), String> {
    x2x_core::ensure_outside_repo(path).map_err(|error| error.to_string())
}

fn configure_title(exe: &Path, data: &Path) -> Result<()> {
    let manifest = exe.with_file_name("MicrosoftGame.config");
    let mut title = if manifest.is_file() {
        let text = std::fs::read_to_string(&manifest)
            .with_context(|| format!("reading {}", manifest.display()))?;
        x2x_hle::runtime::Title::from_manifest(&text)
    } else {
        x2x_hle::runtime::Title::default()
    };
    let folder = if title.id == 0 {
        "default".to_owned()
    } else {
        format!("title-{:08x}", title.id)
    };
    title.storage = data.join(folder);
    x2x_hle::runtime::ensure_outside_repo(&title.storage).map_err(anyhow::Error::msg)?;
    std::fs::create_dir_all(&title.storage)
        .with_context(|| format!("creating {}", title.storage.display()))?;
    std::fs::create_dir_all(title.saves())
        .with_context(|| format!("creating {}", title.saves().display()))?;
    #[cfg(windows)]
    {
        let package = exe
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        x2x_hle::runtime::ensure_outside_repo(package)
            .map_err(anyhow::Error::msg)
            .context("checking console package drive G:")?;
        let temp = title.storage.join("temp");
        x2x_core::ensure_outside_repo(&temp)?;
        std::fs::create_dir_all(&temp).with_context(|| format!("creating {}", temp.display()))?;
        x2x_hle::modules::files::mount_at('G', package);
        x2x_hle::modules::files::mount_at('T', &temp);
    }
    x2x_hle::runtime::set_title(title);
    Ok(())
}

#[cfg(windows)]
struct MappedTitle {
    image: Arc<x2x_loader::LoadedImage>,
    dlls: Vec<(String, x2x_loader::LoadedImage)>,
    report: x2x_loader::BindReport,
    original_hash: String,
    build: Option<&'static x2x_title::KnownBuild>,
    sites: Vec<x2x_title::ResolvedSite<'static>>,
    title_arguments: usize,
}

#[cfg(windows)]
struct RuntimeResolver {
    inner: x2x_hle::HleResolver,
}

impl x2x_loader::ImportResolver for RuntimeResolver {
    fn resolve(&self, dll: &str, symbol: &x2x_pe::ImportSymbol) -> x2x_loader::Resolution {
        let symbol = match symbol {
            x2x_pe::ImportSymbol::Name { hint, name } => x2x_hle::ImportSymbol::Name {
                hint: *hint,
                name: name.clone(),
            },
            x2x_pe::ImportSymbol::Ordinal(ordinal) => x2x_hle::ImportSymbol::Ordinal(*ordinal),
        };
        match x2x_hle::ImportResolver::resolve(&self.inner, dll, &symbol) {
            x2x_hle::Resolution::Found {
                address,
                provenance,
            } => x2x_loader::Resolution::Found {
                address,
                provenance: match provenance {
                    x2x_hle::Provenance::Hle => x2x_loader::Provenance::Hle,
                    x2x_hle::Provenance::Host => x2x_loader::Provenance::Host,
                    x2x_hle::Provenance::Title => x2x_loader::Provenance::Title,
                },
            },
            x2x_hle::Resolution::Missing => x2x_loader::Resolution::Missing,
        }
    }
}

fn title_dll(host: &x2x_hle::HostPolicy, dll: &str) -> bool {
    let lower = dll.to_ascii_lowercase();
    !matches!(lower.as_str(), "d3d12_xs.dll")
        && !host.allows(dll)
        && !x2x_hle::registry().iter().any(|module| module.serves(dll))
}

fn missing_policy(policy: MissingImportPolicy) -> x2x_loader::UnimplementedPolicy {
    match policy {
        MissingImportPolicy::Trap => x2x_loader::UnimplementedPolicy::Trap,
        MissingImportPolicy::Zero => x2x_loader::UnimplementedPolicy::ReturnZero,
    }
}

#[cfg(windows)]
fn map_title(
    exe: &Path,
    cache: &Path,
    missing: MissingImportPolicy,
    strict: bool,
) -> Result<MappedTitle> {
    use x2x_loader::{load, load_title_dlls, prepare};

    let bytes = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = prepare(&bytes).with_context(|| format!("preparing {}", exe.display()))?;
    let original_hash = prepared.original_hash.to_hex().to_string();
    let build = x2x_title::identify(&original_hash);
    let sites = build
        .map(|build| {
            build
                .sites
                .resolve_pe(&bytes)
                .with_context(|| format!("resolving sites for {}", build.label))
        })
        .transpose()?
        .unwrap_or_default();
    let title_dir = exe
        .parent()
        .context("title image has no parent directory")?;
    let host = x2x_hle::HostPolicy::default();
    let title_dlls = load_title_dlls(&prepared.info, title_dir, cache, &|dll| {
        title_dll(&host, dll)
    })?;
    let resolver = RuntimeResolver {
        inner: x2x_hle::HleResolver::new(host),
    };
    let policy = missing_policy(missing);
    for (name, dll) in &title_dlls {
        let report = dll.bind_imports(&resolver, &|_: &str| false, &title_dlls, policy)?;
        if strict && !report.missing.is_empty() {
            bail!(
                "strict binding of {name} left {} unimplemented imports",
                report.missing.len()
            );
        }
        x2x_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }
    let image = Arc::new(load(&prepared, cache)?);
    x2x_hle::runtime::set_main_image(image.base());
    x2x_hle::runtime::set_image_path(image.base(), exe);
    let report = image.bind_imports(&resolver, &|_: &str| false, &title_dlls, policy)?;
    if strict && !report.missing.is_empty() {
        bail!(
            "strict binding left {} unimplemented imports",
            report.missing.len()
        );
    }
    Ok(MappedTitle {
        image,
        dlls: title_dlls,
        report,
        original_hash,
        build,
        sites,
        title_arguments: x2x_hle::runtime::title_args().len(),
    })
}

#[cfg(windows)]
fn print_mapping(exe: &Path, console: ConsoleModel, mapped: &MappedTitle) {
    let report = &mapped.report;
    println!("image: {}", exe.display());
    println!("console: {console:?}");
    println!("title arguments: {}", mapped.title_arguments);
    println!("build: {}", mapped.original_hash);
    if let Some(build) = mapped.build {
        println!("known build: {}", build.label);
    }
    println!("hook sites: {}", mapped.sites.len());
    println!("mapped base: {:#x}", mapped.image.base());
    println!("title DLLs: {}", mapped.dlls.len());
    println!(
        "imports: {} runtime, {} host, {} title, {} unimplemented",
        report.hle,
        report.host,
        report.title,
        report.missing.len()
    );
    for missing in &report.missing {
        println!("  {}!{}", missing.dll, missing.symbol);
    }
}

#[cfg(not(windows))]
fn map_title(
    _exe: &Path,
    _cache: &Path,
    _missing: MissingImportPolicy,
    _strict: bool,
) -> Result<()> {
    bail!("image mapping requires Windows")
}

#[cfg(not(windows))]
fn print_mapping(_exe: &Path, _console: ConsoleModel, _mapped: &()) {}

#[cfg(windows)]
fn install_late_dll_loader(
    exe: &Path,
    cache: &Path,
    dlls: Vec<(String, x2x_loader::LoadedImage)>,
    options: RunOptions,
) -> Result<()> {
    let title_dir = exe
        .parent()
        .context("title image has no parent directory")?
        .to_owned();
    let cache = cache.to_owned();
    let late = LateDlls {
        resolver: Arc::new(RuntimeResolver {
            inner: x2x_hle::HleResolver::new(x2x_hle::HostPolicy::default()),
        }),
        host: x2x_hle::HostPolicy::default(),
        title_dir,
        cache_dir: cache,
        policy: missing_policy(options.unimplemented),
        strict: options.strict,
        mapped: Mutex::new(dlls),
        lock: LoaderLock::default(),
    };
    x2x_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file).map_err(|error| format!("{error:#}"))
    }));
    Ok(())
}

#[cfg(not(windows))]
fn install_late_dll_loader(
    _exe: &Path,
    _cache: &Path,
    _dlls: Vec<()>,
    _options: RunOptions,
) -> Result<()> {
    bail!("image mapping requires Windows")
}

#[cfg(windows)]
struct LateDlls {
    resolver: Arc<RuntimeResolver>,
    host: x2x_hle::HostPolicy,
    title_dir: PathBuf,
    cache_dir: PathBuf,
    policy: x2x_loader::UnimplementedPolicy,
    strict: bool,
    mapped: Mutex<Vec<(String, x2x_loader::LoadedImage)>>,
    lock: LoaderLock,
}

#[cfg(windows)]
impl LateDlls {
    fn load(&self, file: &str) -> Result<Option<usize>> {
        use x2x_hle::runtime::{forget_image, image_named, set_image_path};
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self
                    .mapped
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new =
                    x2x_loader::load_title_dll(file, &self.title_dir, &self.cache_dir, &wanted)?;
                for (name, dll) in &new {
                    let mut available = mapped.clone();
                    available.extend(new.iter().cloned());
                    let report = dll.bind_imports(
                        self.resolver.as_ref(),
                        &|_: &str| false,
                        &available,
                        self.policy,
                    )?;
                    if self.strict && !report.missing.is_empty() {
                        bail!(
                            "strict binding of {name} left {} unimplemented imports",
                            report.missing.len()
                        );
                    }
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(index, (name, dll))| {
                // SAFETY: bound above, with dependencies attached first.
                unsafe { dll.attach() }
                    .err()
                    .map(|error| (index, error.context(format!("attaching {name}"))))
            });
            let Some((index, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            let bases: Vec<_> = new.iter().map(|(_, dll)| dll.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .retain(|(_, dll)| !bases.contains(&dll.base()));
            for (_, done) in new[..=index].iter().rev() {
                // SAFETY: attached, or failing to, on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

#[cfg(windows)]
#[derive(Default)]
struct LoaderLock {
    owner: Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: Condvar,
}

#[cfg(windows)]
impl LoaderLock {
    fn hold<T>(&self, action: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|error| error.into_inner());
        let mut owner = lock();
        while owner.0.is_some_and(|owner| owner != me) {
            owner = self
                .free
                .wait(owner)
                .unwrap_or_else(|error| error.into_inner());
        }
        *owner = (Some(me), owner.1 + 1);
        drop(owner);
        let held = Held { lock: self };
        let result = action();
        drop(held);
        result
    }
}

#[cfg(windows)]
struct Held<'a> {
    lock: &'a LoaderLock,
}

#[cfg(windows)]
impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut owner = self
            .lock
            .owner
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        owner.1 -= 1;
        if owner.1 == 0 {
            owner.0 = None;
            self.lock.free.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_images_are_rejected_before_configuration() {
        let error = run(
            PathBuf::from("definitely-missing-title.exe"),
            RunOptions {
                execute: true,
                strict: false,
                console: ConsoleModel::SeriesX,
                unimplemented: MissingImportPolicy::Trap,
                title_args: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("title image does not exist"));
    }

    #[cfg(windows)]
    #[test]
    fn title_dlls_exclude_host_and_console_modules() {
        let host = x2x_hle::HostPolicy::default();
        assert!(!title_dll(&host, "KERNEL32.dll"));
        assert!(!title_dll(&host, "d3d12_xs.dll"));
        assert!(!title_dll(&host, "xgameruntime.dll"));
        assert!(title_dll(&host, "SyntheticTitle.dll"));
    }

    #[cfg(windows)]
    #[test]
    fn loader_lock_is_reentrant_and_exclusive() {
        let lock = Arc::new(LoaderLock::default());
        assert_eq!(lock.hold(|| lock.hold(|| 7)), 7);
        let order = Arc::new(Mutex::new(Vec::new()));
        let other = lock.hold(|| {
            let (their_lock, their_order) = (lock.clone(), order.clone());
            let other = std::thread::spawn(move || {
                their_lock.hold(|| their_order.lock().unwrap().push(2));
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            order.lock().unwrap().push(1);
            other
        });
        other.join().unwrap();
        assert_eq!(*order.lock().unwrap(), [1, 2]);
    }

    #[cfg(windows)]
    #[test]
    fn loader_lock_is_released_when_the_held_action_panics() {
        let lock = Arc::new(LoaderLock::default());
        let held = lock.clone();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            held.hold(|| panic!("synthetic loader action panic"));
        }));
        assert!(panicked.is_err());

        let other = lock.clone();
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let waiter = std::thread::spawn(move || {
            other.hold(|| done_tx.send(()).unwrap());
        });
        done_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("another thread acquires the released lock");
        waiter.join().unwrap();
    }
}
