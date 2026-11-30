//! Command-line parsing for the read-only phase 1 tools.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::run::{ConsoleModel, MissingImportPolicy};

fn positive_usize(value: &str) -> std::result::Result<usize, String> {
    let value = value.parse::<usize>().map_err(|error| error.to_string())?;
    if value == 0 {
        Err("must be greater than zero".to_owned())
    } else {
        Ok(value)
    }
}

#[derive(Debug, Parser)]
#[command(name = "x2x", version, about = "Xbox Series X|S compatibility layer")]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Print non-executing PE32+ image facts.
    Inspect {
        #[arg(value_name = "EXE|DLL")]
        image: PathBuf,
        /// List every imported function, including delay-load imports.
        #[arg(long)]
        imports: bool,
        /// List every exported function.
        #[arg(long)]
        exports: bool,
    },
    /// Aggregate imported symbols without mapping or running any image.
    ///
    /// With no paths, use the configured game and test-title directories.
    Census {
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Do not count host pass-through as covered.
        #[arg(long)]
        strict: bool,
        /// List every missing `dll!function`, most used first.
        #[arg(long)]
        missing: bool,
    },
    /// List the `dll!export` pairs described by a COFF import library.
    LibExports {
        #[arg(value_name = "IMPORT.LIB")]
        lib: PathBuf,
        /// List every export, not just per-DLL counts.
        #[arg(long)]
        list: bool,
    },
    /// Inspect DXBC/DXIL shader containers without translating or running them.
    ShaderInfo {
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// List every container part and Xbox wrapper marker.
        #[arg(long)]
        verbose: bool,
        /// Disassemble native GFX10 instructions (implies verbose).
        #[arg(long)]
        disasm: bool,
    },
    /// Inspect or cache the available GFX10 front-end analysis.
    ///
    /// DXIL emission, validation and host pipeline creation require backends
    /// that are not present in the current shader/GPU crates; requesting those
    /// modes reports an explicit error instead of claiming success.
    Translate {
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Validate emitted SM 6.6 DXIL (unavailable without an emitter).
        #[arg(long)]
        validate: bool,
        /// Build host pipelines (unavailable without a D3D12 backend).
        #[arg(long)]
        pipelines: bool,
        /// List containers and native programs without writing a cache.
        #[arg(long, conflicts_with = "cache")]
        list: bool,
        /// Number of parallel file-analysis workers.
        #[arg(
            long,
            default_value_t = 1,
            value_parser = positive_usize
        )]
        jobs: usize,
        /// Cache deterministic native analysis outside the repository.
        #[arg(long)]
        cache: bool,
        /// Restrict analysis to container digests listed in this file.
        #[arg(long, value_name = "HASH_FILE")]
        warm: Option<PathBuf>,
    },
    /// Pre-cache native shader analysis for every discovered container.
    ///
    /// This is not DXIL pretranslation while the emitter is absent; the command
    /// says so explicitly and lists every container as untranslated.
    Shaders {
        #[arg(value_name = "PATH")]
        paths: Vec<PathBuf>,
        /// Number of parallel file-analysis workers.
        #[arg(
            long,
            default_value_t = 1,
            value_parser = positive_usize
        )]
        jobs: usize,
        /// Write untranslated container digests and reasons outside the repo.
        #[arg(long, value_name = "FILE")]
        list: Option<PathBuf>,
    },
    /// Build host pipelines recorded by previous title runs.
    ///
    /// The host pipeline backend and pipeline-book reader are not available in
    /// the current CLI dependencies, so this command fails explicitly.
    Warm {
        /// Number of isolated compiler workers.
        #[arg(
            long,
            default_value_t = 1,
            value_parser = positive_usize
        )]
        jobs: usize,
        /// Maximum number of pipelines to build.
        #[arg(long, value_parser = positive_usize)]
        limit: Option<usize>,
        /// Rebuild pipelines that already have cache entries.
        #[arg(long)]
        again: bool,
        /// Restrict warming to pipelines used by recorded runs.
        #[arg(long)]
        used: bool,
    },
    /// Replay an `x2x-title` synthetic CPU recording byte for byte.
    ///
    /// This is not D3D12 capture/replay and does not use a GPU.
    Replay {
        #[arg(value_name = "FOLDER")]
        folder: PathBuf,
        /// Number of times to execute and compare the recording.
        #[arg(
            long,
            default_value_t = 1,
            value_parser = positive_usize
        )]
        loops: usize,
    },
    /// Map and bind a title image without starting it.
    Run {
        #[arg(value_name = "EXE")]
        exe: PathBuf,
        /// Start the title after initialization.
        #[arg(long)]
        execute: bool,
        /// Refuse unimplemented imports after binding.
        #[arg(long)]
        strict: bool,
        /// Behavior of generated unimplemented-import thunks.
        #[arg(long, value_enum, default_value_t = MissingImportPolicy::Trap)]
        unimplemented: MissingImportPolicy,
        /// Console memory and device model presented to the title.
        #[arg(long, value_enum, default_value_t = ConsoleModel::SeriesX)]
        console: ConsoleModel,
        /// Arguments passed to the title after `--`.
        #[arg(last = true, value_name = "TITLE_ARGUMENT")]
        title_args: Vec<String>,
    },
    /// Show the resolved configuration and check its paths.
    Config,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_command_is_allowed_for_version_output() {
        let cli = Cli::try_parse_from(["x2x"]).unwrap();
        assert!(cli.command.is_none());
    }

    #[test]
    fn inspect_keeps_the_single_positional_path_and_accepts_detail_flags() {
        let cli =
            Cli::try_parse_from(["x2x", "inspect", "title.exe", "--imports", "--exports"]).unwrap();
        let Some(Command::Inspect {
            image,
            imports,
            exports,
        }) = cli.command
        else {
            panic!("expected inspect");
        };
        assert_eq!(image, PathBuf::from("title.exe"));
        assert!(imports);
        assert!(exports);
    }

    #[test]
    fn inspect_requires_a_path() {
        assert!(Cli::try_parse_from(["x2x", "inspect"]).is_err());
    }

    #[test]
    fn census_accepts_one_path_for_backwards_compatibility() {
        let cli = Cli::try_parse_from(["x2x", "census", "title.exe"]).unwrap();
        let Some(Command::Census {
            paths,
            strict,
            missing,
        }) = cli.command
        else {
            panic!("expected census");
        };
        assert_eq!(paths, vec![PathBuf::from("title.exe")]);
        assert!(!strict);
        assert!(!missing);
    }

    #[test]
    fn census_accepts_zero_or_multiple_paths_and_both_flags() {
        let empty = Cli::try_parse_from(["x2x", "census"]).unwrap();
        let Some(Command::Census { paths, .. }) = empty.command else {
            panic!("expected census");
        };
        assert!(paths.is_empty());

        let cli =
            Cli::try_parse_from(["x2x", "census", "first", "second", "--strict", "--missing"])
                .unwrap();
        let Some(Command::Census {
            paths,
            strict,
            missing,
        }) = cli.command
        else {
            panic!("expected census");
        };
        assert_eq!(paths, vec![PathBuf::from("first"), PathBuf::from("second")]);
        assert!(strict);
        assert!(missing);
    }

    #[test]
    fn lib_exports_parses_its_path_and_list_flag() {
        let cli = Cli::try_parse_from(["x2x", "lib-exports", "runtime.lib", "--list"]).unwrap();
        let Some(Command::LibExports { lib, list }) = cli.command else {
            panic!("expected lib-exports");
        };
        assert_eq!(lib, PathBuf::from("runtime.lib"));
        assert!(list);
    }

    #[test]
    fn shader_info_accepts_paths_and_detail_flags() {
        let cli = Cli::try_parse_from([
            "x2x",
            "shader-info",
            "shaders.bin",
            "other",
            "--verbose",
            "--disasm",
        ])
        .unwrap();
        let Some(Command::ShaderInfo {
            paths,
            verbose,
            disasm,
        }) = cli.command
        else {
            panic!("expected shader-info");
        };
        assert_eq!(
            paths,
            vec![PathBuf::from("shaders.bin"), PathBuf::from("other")]
        );
        assert!(verbose);
        assert!(disasm);
    }

    #[test]
    fn run_parses_execution_policy_console_and_trailing_arguments() {
        let cli = Cli::try_parse_from([
            "x2x",
            "run",
            "title.exe",
            "--execute",
            "--strict",
            "--unimplemented",
            "zero",
            "--console",
            "series-s",
            "--",
            "-windowed",
            "arg with spaces",
        ])
        .unwrap();
        let Some(Command::Run {
            exe,
            execute,
            strict,
            unimplemented,
            console,
            title_args,
        }) = cli.command
        else {
            panic!("expected run");
        };
        assert_eq!(exe, PathBuf::from("title.exe"));
        assert!(execute);
        assert!(strict);
        assert_eq!(unimplemented, MissingImportPolicy::Zero);
        assert_eq!(console, ConsoleModel::SeriesS);
        assert_eq!(title_args, vec!["-windowed", "arg with spaces"]);
    }

    #[test]
    fn run_defaults_to_non_executing_series_x_with_traps() {
        let cli = Cli::try_parse_from(["x2x", "run", "title.exe"]).unwrap();
        let Some(Command::Run {
            execute,
            strict,
            unimplemented,
            console,
            title_args,
            ..
        }) = cli.command
        else {
            panic!("expected run");
        };
        assert!(!execute);
        assert!(!strict);
        assert_eq!(unimplemented, MissingImportPolicy::Trap);
        assert_eq!(console, ConsoleModel::SeriesX);
        assert!(title_args.is_empty());
    }

    #[test]
    fn translate_parses_inventory_cache_selection_and_worker_flags() {
        let cli = Cli::try_parse_from([
            "x2x",
            "translate",
            "first.bin",
            "second.bin",
            "--cache",
            "--jobs",
            "4",
            "--warm",
            "hashes.txt",
        ])
        .unwrap();
        let Some(Command::Translate {
            paths,
            validate,
            pipelines,
            list,
            jobs,
            cache,
            warm,
        }) = cli.command
        else {
            panic!("expected translate");
        };
        assert_eq!(
            paths,
            vec![PathBuf::from("first.bin"), PathBuf::from("second.bin")]
        );
        assert!(!validate);
        assert!(!pipelines);
        assert!(!list);
        assert_eq!(jobs, 4);
        assert!(cache);
        assert_eq!(warm, Some(PathBuf::from("hashes.txt")));
    }

    #[test]
    fn translate_parses_read_only_list_and_unavailable_backend_modes() {
        for args in [
            vec!["x2x", "translate", "--list"],
            vec!["x2x", "translate", "--validate"],
            vec!["x2x", "translate", "--pipelines"],
        ] {
            let cli = Cli::try_parse_from(args.iter().copied()).unwrap();
            let Some(Command::Translate {
                list,
                validate,
                pipelines,
                jobs,
                cache,
                ..
            }) = cli.command
            else {
                panic!("expected translate");
            };
            assert_eq!(jobs, 1);
            assert!(!cache);
            assert_eq!(list, args.contains(&"--list"));
            assert_eq!(validate, args.contains(&"--validate"));
            assert_eq!(pipelines, args.contains(&"--pipelines"));
        }
    }

    #[test]
    fn shaders_parses_parallel_jobs_and_an_external_list_file() {
        let cli = Cli::try_parse_from([
            "x2x",
            "shaders",
            "archive.bin",
            "--jobs",
            "3",
            "--list",
            "untranslated.txt",
        ])
        .unwrap();
        let Some(Command::Shaders { paths, jobs, list }) = cli.command else {
            panic!("expected shaders");
        };
        assert_eq!(paths, vec![PathBuf::from("archive.bin")]);
        assert_eq!(jobs, 3);
        assert_eq!(list, Some(PathBuf::from("untranslated.txt")));
    }

    #[test]
    fn warm_parses_limits_and_selection_flags() {
        let cli = Cli::try_parse_from([
            "x2x", "warm", "--jobs", "2", "--limit", "10", "--again", "--used",
        ])
        .unwrap();
        let Some(Command::Warm {
            jobs,
            limit,
            again,
            used,
        }) = cli.command
        else {
            panic!("expected warm");
        };
        assert_eq!(jobs, 2);
        assert_eq!(limit, Some(10));
        assert!(again);
        assert!(used);
    }

    #[test]
    fn replay_parses_a_folder_and_a_positive_loop_count() {
        let cli = Cli::try_parse_from(["x2x", "replay", "capture", "--loops", "2"]).unwrap();
        let Some(Command::Replay { folder, loops }) = cli.command else {
            panic!("expected replay");
        };
        assert_eq!(folder, PathBuf::from("capture"));
        assert_eq!(loops, 2);
    }

    #[test]
    fn worker_counts_and_limits_must_be_positive() {
        for args in [
            vec!["x2x", "translate", "--jobs", "0"],
            vec!["x2x", "shaders", "--jobs", "0"],
            vec!["x2x", "warm", "--jobs", "0"],
            vec!["x2x", "warm", "--limit", "0"],
            vec!["x2x", "replay", "capture", "--loops", "0"],
        ] {
            assert!(
                Cli::try_parse_from(args.iter().copied()).is_err(),
                "accepted {args:?}"
            );
        }
        assert!(Cli::try_parse_from(["x2x", "translate", "--list", "--cache"]).is_err());
        let filtered =
            Cli::try_parse_from(["x2x", "translate", "--list", "--warm", "hashes.txt"]).unwrap();
        assert!(matches!(
            filtered.command,
            Some(Command::Translate {
                list: true,
                warm: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn config_parses_without_arguments() {
        let cli = Cli::try_parse_from(["x2x", "config"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Config)));
    }

    #[test]
    fn unknown_commands_and_flags_are_rejected() {
        assert!(Cli::try_parse_from(["x2x", "unknown"]).is_err());
        assert!(Cli::try_parse_from(["x2x", "config", "--strict"]).is_err());
    }
}
