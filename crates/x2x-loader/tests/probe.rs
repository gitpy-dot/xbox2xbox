//! Windows integration tests against our synthetic probe, never a game or GPU.
//!
//! The probe is built on demand. DLL behavior is serialized because thread
//! notifications and process-exit detach are process-wide loader state.

#[cfg(windows)]
mod windows {

    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, MutexGuard, OnceLock};

    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateThread, GetCurrentProcessId, WaitForSingleObject,
    };
    use x2x_loader::{
        ImportResolver, Provenance, Resolution, UnimplementedPolicy, load, load_title_dll,
        load_title_dlls, prepare,
    };
    use x2x_pe::ImportSymbol;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|error| error.into_inner())
    }

    struct Fixture {
        dll: PathBuf,
        title: PathBuf,
        exe: PathBuf,
    }

    fn build_gnu_tls_exe(output: &Path) -> std::result::Result<(), String> {
        let source = output.with_extension("c");
        std::fs::write(
            &source,
            r#"
typedef unsigned long long usize_t;
typedef unsigned int u32_t;
__asm__(
    ".section .tls,\"r\"\n"
    ".globl __tls_start__\n"
    "__tls_start__:\n"
    ".byte 0\n"
    ".globl __tls_end__\n"
    "__tls_end__:\n");
__attribute__((used)) volatile u32_t _tls_index = 0;
typedef struct {
    usize_t start, end, index, callbacks;
    u32_t zero_fill, characteristics;
} tls_directory64;
extern char __tls_start__, __tls_end__;
__attribute__((used, section(".rdata$tls"), aligned(8)))
tls_directory64 _tls_used = {
    (usize_t)&__tls_start__, (usize_t)&__tls_end__, (usize_t)&_tls_index, 0, 0, 0
};
__attribute__((used)) u32_t probe_entry(void) {
    usize_t assigned_slot, tls_array, stack_base = 0, stack_limit = 0;
    extern void GetCurrentThreadStackLimits(usize_t *, usize_t *);
    __asm__ volatile("mov %%gs:0x58, %0" : "=r"(assigned_slot));
    __asm__ volatile("xor %%ecx, %%ecx; mov %%gs:0x58(%%rcx), %0"
                     : "=r"(tls_array) : : "ecx");
    GetCurrentThreadStackLimits(&stack_limit, &stack_base);
    if (assigned_slot >= tls_array && ((assigned_slot - tls_array) & 7) == 0)
        return (u32_t)(stack_base - stack_limit);
    return 0xdead0001;
}
"#,
        )
        .map_err(|error| error.to_string())?;
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let libdir = Command::new(&rustc)
            .args([
                "--print",
                "target-libdir",
                "--target",
                "x86_64-pc-windows-gnu",
            ])
            .output()
            .map_err(|error| format!("locating GNU import libraries: {error}"))?;
        if !libdir.status.success() {
            return Err(format!(
                "locating GNU import libraries failed: {}",
                String::from_utf8_lossy(&libdir.stderr)
            ));
        }
        let libraries = PathBuf::from(String::from_utf8_lossy(&libdir.stdout).trim());
        let result = Command::new("clang")
            .args([
                "--target=x86_64-w64-windows-gnu",
                "-fuse-ld=lld",
                "-nostdlib",
                "-O0",
            ])
            .arg("-o")
            .arg(output)
            .arg(&source)
            .arg(format!("-L{}", libraries.join("self-contained").display()))
            .arg("-lkernel32")
            .args([
                "-Wl,--entry,probe_entry",
                "-Wl,--stack,8388608",
                "-Wl,--image-base,0x140000000",
            ])
            .output()
            .map_err(|error| format!("building the GNU TLS probe (clang is required): {error}"))?;
        if !result.status.success() {
            return Err(format!(
                "building the GNU TLS probe failed:\n{}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            ));
        }
        Ok(())
    }

    fn fixture() -> &'static Fixture {
        static FIXTURE: OnceLock<std::result::Result<Fixture, String>> = OnceLock::new();
        FIXTURE
            .get_or_init(build_fixture)
            .as_ref()
            .unwrap_or_else(|error| panic!("{error}"))
    }

    fn build_fixture() -> std::result::Result<Fixture, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let target = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target").join("loader-probe-build"))
            .join("probe");
        std::fs::create_dir_all(&target).map_err(|error| error.to_string())?;
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let target_triple = if cfg!(target_env = "msvc") {
            "x86_64-pc-windows-msvc"
        } else {
            "x86_64-pc-windows-gnu"
        };
        let output = Command::new(&cargo)
            .args(["build", "--offline"])
            .args([
                "--manifest-path",
                root.join("tests/fixtures/probe/Cargo.toml")
                    .to_str()
                    .unwrap(),
                "--target",
                target_triple,
                "--target-dir",
                target.to_str().unwrap(),
                "--lib",
                "--bin",
                "probe-exe",
            ])
            .output()
            .map_err(|error| format!("building the synthetic probe: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "building the synthetic probe failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        let title_output = Command::new(&cargo)
            .args(["build", "--offline"])
            .args([
                "--manifest-path",
                root.join("tests/fixtures/probe/title/Cargo.toml")
                    .to_str()
                    .unwrap(),
                "--target",
                target_triple,
                "--target-dir",
                target.to_str().unwrap(),
                "--lib",
            ])
            .output()
            .map_err(|error| format!("building the synthetic title DLL: {error}"))?;
        if !title_output.status.success() {
            return Err(format!(
                "building the synthetic title DLL failed:\n{}\n{}",
                String::from_utf8_lossy(&title_output.stdout),
                String::from_utf8_lossy(&title_output.stderr)
            ));
        }
        let debug = target.join(target_triple).join("debug");
        let dll = debug.join("x2x_probe.dll");
        let title = debug.join("x2x_probe_title.dll");
        let exe = debug.join("probe-exe.exe");
        if cfg!(target_env = "gnu") {
            build_gnu_tls_exe(&exe)?;
        }
        if !dll.is_file() || !title.is_file() || !exe.is_file() {
            return Err(format!(
                "probe build did not produce {}, {} and {}",
                dll.display(),
                title.display(),
                exe.display()
            ));
        }
        Ok(Fixture { dll, title, exe })
    }

    unsafe extern "system" fn runtime_initialize() -> i32 {
        0x1111
    }

    unsafe extern "system" fn synthetic_tick() -> u32 {
        0x2222
    }

    unsafe extern "system" fn synthetic_delayed() -> u32 {
        0x3333
    }

    struct Resolver;

    impl ImportResolver for Resolver {
        fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
            let ImportSymbol::Name { name, .. } = symbol else {
                return Resolution::Missing;
            };
            let address = match (dll.to_ascii_lowercase().as_str(), name.as_str()) {
                ("x2x_probe_override.dll", "X2XProbeRuntimeInitialize") => {
                    runtime_initialize as *const () as usize
                }
                ("kernel32.dll", "GetTickCount") => synthetic_tick as *const () as usize,
                ("x2x_probe_delayed.dll", "X2XProbeDelayed") => {
                    synthetic_delayed as *const () as usize
                }
                _ => return Resolution::Missing,
            };
            Resolution::Found {
                address,
                provenance: Provenance::Hle,
            }
        }
    }

    fn host_policy(dll: &str) -> bool {
        dll.eq_ignore_ascii_case("kernel32.dll")
    }

    unsafe fn call0<T: Copy>(image: &x2x_loader::LoadedImage, name: &str) -> T {
        let address = image
            .export(name)
            .unwrap_or_else(|| panic!("probe export {name}"));
        // SAFETY: each test names a no-argument export with the matching return type.
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn() -> T>(address)() }
    }

    #[test]
    fn resolver_precedence_stubs_and_lifecycle_are_exercised_by_the_probe() {
        let _serial = serial();
        let fixture = fixture();
        let title = tempfile::tempdir().unwrap();
        std::fs::copy(&fixture.title, title.path().join("x2x_probe_title.dll")).unwrap();
        let cache = title.path().join("cache");

        let original = std::fs::read(&fixture.dll).unwrap();
        let prepared = prepare(&original).unwrap();
        let main = load(&prepared, &cache).unwrap();
        let dlls = load_title_dlls(main.info(), title.path(), &cache, &|name| {
            name.eq_ignore_ascii_case("x2x_probe_title.dll")
        })
        .unwrap();
        assert_eq!(dlls.len(), 1, "the copied title DLL must be mapped");

        let report = main
            .bind_imports(
                &Resolver,
                &host_policy,
                &dlls,
                UnimplementedPolicy::ReturnZero,
            )
            .unwrap();
        let title_report = dlls[0]
            .1
            .bind_imports(
                &Resolver,
                &host_policy,
                &dlls,
                UnimplementedPolicy::ReturnZero,
            )
            .unwrap();
        assert!(report.host >= 1, "{report:#?}");
        assert!(title_report.host >= 1, "{title_report:#?}");
        assert_eq!(report.title, 1, "{report:#?}");
        assert!(report.missing.iter().any(|missing| {
            missing.dll.eq_ignore_ascii_case("x2x_probe_missing.dll")
                && missing.symbol == "X2XProbeMissing"
        }));

        // Runtime overrides beat a permitted host export and title exports are used
        // only after both earlier tiers miss. The delay import is already bound.
        // SAFETY: the probe exports these exact no-argument signatures.
        assert_eq!(
            unsafe {
                // SAFETY: the probe exports this exact no-argument signature.
                call0::<i32>(&main, "probe_runtime_initialize")
            },
            0x1111
        );
        // SAFETY: the override returns the synthetic marker.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_tick_override")
            },
            0x2222
        );
        // SAFETY: the host import was resolved and the probe export returns a PID.
        let host_pid = unsafe {
            // SAFETY: the named probe export has this test's exact signature.
            call0::<u32>(&main, "probe_host_pid")
        };
        // SAFETY: plain query of this test process.
        let expected_pid = unsafe { GetCurrentProcessId() };
        assert_eq!(host_pid, expected_pid);
        // SAFETY: the title DLL export was resolved through the title tier.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_title_export")
            },
            0x5151
        );
        // SAFETY: the eager delay-IAT binding returns the synthetic marker.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_delayed_override")
            },
            0x3333
        );
        let before = x2x_loader::unimplemented_call_count();
        // SAFETY: the missing import has a ReturnZero generated stub.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u64>(&main, "probe_missing")
            },
            0
        );
        assert!(x2x_loader::unimplemented_call_count() > before);

        // Mapping and binding must be inert; only explicit attach runs TLS and DllMain.
        // SAFETY: this counter export runs no title lifecycle code.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_process_attaches")
            },
            0
        );
        // SAFETY: this counter export runs no title lifecycle code.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_tls_process_attaches")
            },
            0
        );
        assert_eq!(x2x_loader::disable_thread_calls(main.base()), Some(false));

        // SAFETY: every import of the main image and its title DLL is bound.
        unsafe { main.attach() }.unwrap();
        // SAFETY: attach completed and this counter export remains valid.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_process_attaches")
            },
            1
        );
        // SAFETY: attach completed and this counter export remains valid.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_tls_process_attaches")
            },
            1
        );

        // SAFETY: the attached probe's counter export remains valid.
        let starts = unsafe {
            // SAFETY: the named probe export has this test's exact signature.
            call0::<u64>(&main, "probe_thread_starts")
        };
        let thread_image = main.clone();
        let thread = std::thread::spawn(move || {
            // SAFETY: the attached probe's lifecycle callback runs before Rust's
            // thread state is ready; its DllMain only calls a bound host API.
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u64>(&thread_image, "probe_thread_starts")
            }
        });
        thread.join().unwrap();
        // SAFETY: the worker exited and the attached image is still valid.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u64>(&main, "probe_thread_starts")
            },
            starts + 0x0000_0001_0000_0001,
            "Rust-created thread missed a lifecycle notification"
        );

        // Windows-created threads must receive both TLS and DllMain notifications.
        // SAFETY: the attached probe's counter export remains valid.
        let before_windows = unsafe {
            // SAFETY: the named probe export has this test's exact signature.
            call0::<u64>(&main, "probe_thread_starts")
        };
        WINDOWS_THREAD_IMAGE.store(
            (&main as *const x2x_loader::LoadedImage) as usize,
            Ordering::Release,
        );
        // SAFETY: null security attributes are valid, and the published image
        // pointer stays live until the returned thread handle is joined.
        let windows_thread = unsafe {
            CreateThread(
                std::ptr::null(),
                0,
                Some(count_windows_thread),
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
            )
        };
        assert!(!windows_thread.is_null());
        // SAFETY: waits on our live thread handle with a bounded timeout.
        assert_eq!(
            unsafe {
                // SAFETY: this is our live thread handle and the timeout is bounded.
                WaitForSingleObject(windows_thread, 10_000)
            },
            WAIT_OBJECT_0
        );
        // SAFETY: closes our own thread handle after waiting for it.
        unsafe { CloseHandle(windows_thread) };
        WINDOWS_THREAD_IMAGE.store(0, Ordering::Release);
        // SAFETY: the Windows-created thread exited before this call.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u64>(&main, "probe_thread_starts")
            },
            before_windows + 0x0000_0001_0000_0001,
            "one TLS callback and one DllMain callback per thread"
        );

        // SAFETY: no other thread is using the attached image.
        unsafe { main.detach() };
        // SAFETY: detach completed and this counter export remains valid.
        assert_eq!(
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<u32>(&main, "probe_detaches")
            },
            1
        );
        for (_, dll) in dlls {
            // SAFETY: the title DLL was never attached and no pointer escapes.
            unsafe { dll.unload() };
        }
        // SAFETY: detached, and no pointer into the image escapes.
        unsafe { main.unload() };
    }

    static WINDOWS_THREAD_IMAGE: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn count_windows_thread(_: *mut c_void) -> u32 {
        // SAFETY: the test publishes a live image pointer before CreateThread and
        // waits for this thread before clearing it or unloading the image.
        let image = unsafe {
            &*(WINDOWS_THREAD_IMAGE.load(Ordering::Acquire) as *const x2x_loader::LoadedImage)
        };
        // SAFETY: the probe is attached with all lifecycle imports bound.
        unsafe {
            // SAFETY: the named probe export has this test's exact signature.
            call0::<u64>(image, "probe_thread_starts")
        };
        0
    }

    #[test]
    fn exe_entry_runs_on_the_requested_stack_and_uses_its_assigned_tls_slot() {
        let _serial = serial();
        let fixture = fixture();
        let cache = tempfile::tempdir().unwrap();
        let original = std::fs::read(&fixture.exe).unwrap();
        let prepared = prepare(&original).unwrap();
        assert!(!prepared.info.is_dll());
        assert_eq!(prepared.info.stack_reserve, 8 << 20);
        let main = std::sync::Arc::new(load(&prepared, cache.path()).unwrap());
        let tls = prepared.info.tls.as_ref().unwrap();
        let index_field = main.base() + tls.directory_rva as usize + 16;
        // SAFETY: the mapped TLS directory's relocated index pointer is readable.
        let index_at = unsafe { *(index_field as *const usize) as *const u32 };
        // SAFETY: it names the mapped image's TLS index DWORD.
        let assigned_index = unsafe { index_at.read_unaligned() };
        assert!(assigned_index < 1024, "invalid assigned TLS index");
        let cleanup = main.clone();
        main.bind_imports(
            &Resolver,
            &host_policy,
            &[],
            UnimplementedPolicy::ReturnZero,
        )
        .unwrap();

        // SAFETY: the no-std probe entry has its host import bound.
        let observed = unsafe { main.clone().spawn_main(Vec::new()) }
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        assert_ne!(
            observed, 0xdead_0001,
            "entry did not use its assigned TLS slot"
        );
        let span = u64::from(observed);
        assert!(span >= prepared.info.stack_reserve, "stack span {span:#x}");

        // SAFETY: entry returned and no title thread remains.
        unsafe { cleanup.detach() };
        // SAFETY: detached, and no pointer into the image escapes.
        unsafe { x2x_loader::LoadedImage::clone(&cleanup).unload() };
    }

    #[test]
    fn a_non_pe_title_dll_is_named_and_repo_outputs_are_refused() {
        let _serial = serial();
        let title = tempfile::tempdir().unwrap();
        std::fs::write(title.path().join("broken.dll"), b"not a PE image").unwrap();
        let error = load_title_dll(
            "broken.dll",
            title.path(),
            &title.path().join("cache"),
            &|_| true,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("broken.dll"), "{error:#}");

        let prepared = prepare(&std::fs::read(&fixture().dll).unwrap()).unwrap();
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let error = load(&prepared, &repo).unwrap_err();
        assert!(format!("{error:#}").contains("source tree"), "{error:#}");
    }

    #[test]
    fn crash_report_names_the_faulting_module_rva_and_unwinds_the_thread() {
        let _serial = serial();
        let output = tempfile::tempdir().unwrap();
        let log = output.path().join("crashes.log");
        let prepared = prepare(&std::fs::read(&fixture().dll).unwrap()).unwrap();
        let prepared_name = prepared.file_name();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "windows::crash_child::run", "--nocapture"])
            .env("X2X_TEST_CRASH_CHILD", "1")
            .env("X2X_TEST_CRASH_LOG", &log)
            .output()
            .unwrap();
        assert!(
            !child.status.success(),
            "child must terminate on its synthetic fault"
        );
        let report = std::fs::read_to_string(&log).unwrap();
        assert!(
            report.contains(&format!(" at {prepared_name}+0x")),
            "{report}"
        );
        assert!(report.contains("  #0"), "faulting frame missing: {report}");
        assert!(
            report.contains("write 0x0"),
            "fault detail missing: {report}"
        );
    }

    mod crash_child {
        use super::*;

        #[test]
        fn run() {
            if std::env::var_os("X2X_TEST_CRASH_CHILD").is_none() {
                eprintln!("crash child: skipped (not launched by its parent)");
                return;
            }
            let fixture = fixture();
            let cache = tempfile::tempdir().unwrap();
            let prepared = prepare(&std::fs::read(&fixture.dll).unwrap()).unwrap();
            let main = load(&prepared, cache.path()).unwrap();
            main.bind_imports(&Resolver, &host_policy, &[], UnimplementedPolicy::Trap)
                .unwrap();
            x2x_loader::crash::log_crashes_to(
                std::env::var_os("X2X_TEST_CRASH_LOG").unwrap().into(),
            );
            x2x_loader::crash::report_crashes();
            // SAFETY: changes only this child process's fatal-error dialog policy.
            unsafe {
                windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode(
                    windows_sys::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX,
                );
            }
            // SAFETY: this child exists only to fault; the parent observes its exit.
            unsafe {
                // SAFETY: the named probe export has this test's exact signature.
                call0::<()>(&main, "probe_crash")
            };
        }
    }
}

#[cfg(not(windows))]
#[test]
fn windows_integration_tests_skip_off_windows() {
    eprintln!("Windows loader integration tests: skipped");
}
