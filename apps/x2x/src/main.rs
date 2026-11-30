//! Command-line entry point for xbox2xbox.

use anyhow::Result;
use clap::Parser;

mod cli;

use cli::{Cli, Command};
use x2x::{census, config, inspect, replay, run, shader_info, shaders};

fn main() -> Result<()> {
    x2x_core::logging::init("info");
    match Cli::parse().command {
        None => println!("x2x {}", env!("CARGO_PKG_VERSION")),
        Some(Command::Inspect {
            image,
            imports,
            exports,
        }) => inspect::run(&image, imports, exports)?,
        Some(Command::Census {
            paths,
            strict,
            missing,
        }) => census::run(paths, strict, missing)?,
        Some(Command::LibExports { lib, list }) => inspect::run_lib_exports(&lib, list)?,
        Some(Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        }) => shader_info::run(&paths, verbose || disasm, disasm)?,
        Some(Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            cache,
            warm,
        }) => shaders::run_translate(
            paths,
            shaders::TranslateOptions {
                validate,
                pipelines,
                list,
                jobs,
                cache,
                warm,
            },
        )?,
        Some(Command::Shaders { paths, jobs, list }) => {
            shaders::run_shaders(paths, shaders::ShadersOptions { jobs, list })?
        }
        Some(Command::Warm {
            jobs,
            limit,
            again,
            used,
        }) => shaders::run_warm(shaders::WarmOptions {
            jobs,
            limit,
            again,
            used,
        })?,
        Some(Command::Replay { folder, loops }) => replay::run(folder, loops)?,
        Some(Command::Run {
            exe,
            execute,
            strict,
            unimplemented,
            console,
            title_args,
        }) => run::run(
            exe,
            run::RunOptions {
                execute,
                strict,
                console,
                unimplemented,
                title_args,
            },
        )?,
        Some(Command::Config) => config::run()?,
    }
    Ok(())
}
