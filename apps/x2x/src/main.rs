//! Command-line entry point for xbox2xbox.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(about = "Xbox Series X|S compatibility layer")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print non-executing PE32+ image facts.
    Inspect { image: PathBuf },
    /// List imported DLLs without mapping or running the image.
    Census { image: PathBuf },
}

fn main() -> anyhow::Result<()> {
    x2x_core::logging::init("info");
    match Cli::parse().command {
        None => println!("x2x {}", env!("CARGO_PKG_VERSION")),
        Some(Command::Inspect { image }) => inspect(&image)?,
        Some(Command::Census { image }) => census(&image)?,
    }
    Ok(())
}

fn read_image(path: &PathBuf) -> anyhow::Result<Vec<u8>> {
    std::fs::read(path).map_err(|error| anyhow::anyhow!("reading {}: {error}", path.display()))
}

fn inspect(path: &PathBuf) -> anyhow::Result<()> {
    let info = x2x_pe::ImageInfo::parse(&read_image(path)?)?;
    println!("machine: AMD64");
    println!("kind: {}", if info.is_dll() { "DLL" } else { "EXE" });
    println!("subsystem: {}", info.subsystem);
    println!("image base: 0x{:x}", info.image_base);
    println!("entry RVA: 0x{:x}", info.entry_rva);
    println!("sections: {}", info.sections.len());
    println!("imports: {} DLLs", info.imports.len());
    Ok(())
}

fn census(path: &PathBuf) -> anyhow::Result<()> {
    let info = x2x_pe::ImageInfo::parse(&read_image(path)?)?;
    for import in info.imports {
        println!("{}\tunknown", import.dll);
    }
    Ok(())
}
