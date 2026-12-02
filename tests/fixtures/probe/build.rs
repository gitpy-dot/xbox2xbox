use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let windows =
        env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows"));
    if !windows {
        return;
    }

    match env::var_os("CARGO_CFG_TARGET_ENV").as_deref() {
        Some(target_env) if target_env == std::ffi::OsStr::new("msvc") => {
            // The DLL has one delay import. Loader tests bind its delay-IAT eagerly.
            println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:x2x_probe_delayed.dll");
            println!("cargo:rustc-link-arg-cdylib=/DEFAULTLIB:delayimp.lib");

            // The executable is a no-std PE with our own entry point, so loading
            // it as a DLL and calling that entry cannot make the host CRT exit.
            // Modern msvcrt.lib no longer carries memcpy/__CxxFrameHandler3, so
            // the image supplies its own (see main.rs) and links no CRT at all.
            println!("cargo:rustc-link-arg-bin=probe-exe=/NODEFAULTLIB");
            println!("cargo:rustc-link-arg-bin=probe-exe=/SUBSYSTEM:CONSOLE");
            println!("cargo:rustc-link-arg-bin=probe-exe=/ENTRY:probe_entry");
            println!("cargo:rustc-link-arg-bin=probe-exe=/STACK:8388608");
        }
        Some(target_env) if target_env == std::ffi::OsStr::new("gnu") => {
            let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
            let definition = out.join("x2x_probe_delayed.def");
            let library = out.join("libx2x_probe_delayed_delay.a");
            std::fs::write(
                &definition,
                "LIBRARY x2x_probe_delayed.dll\nEXPORTS\n  X2XProbeDelayed\n",
            )
            .expect("writing synthetic delay-import definition");
            let status = Command::new("dlltool")
                .args(["-m", "i386:x86-64", "--input-def"])
                .arg(&definition)
                .arg("--output-delaylib")
                .arg(&library)
                .status()
                .expect("running dlltool for the synthetic delay import");
            assert!(
                status.success(),
                "dlltool failed to create a delay-import library"
            );
            println!("cargo:rustc-link-search=native={}", out.display());
            println!("cargo:rustc-link-lib=static=x2x_probe_delayed_delay");

            // GNU equivalents of the MSVC no-CRT entry and stack directives.
            println!("cargo:rustc-link-arg-bin=probe-exe=-nostartfiles");
            println!("cargo:rustc-link-arg-bin=probe-exe=-Wl,--entry,probe_entry");
            println!("cargo:rustc-link-arg-bin=probe-exe=-Wl,--stack,8388608");
        }
        _ => panic!("the synthetic loader probe supports only Windows MSVC and GNU targets"),
    }
}
