//! Configuration reporting and read-only path checks.

use std::path::Path;

use anyhow::{Context, Result};
use x2x_core::{Config, ensure_outside_repo};

use crate::line;

/// Loads, displays and validates the resolved configuration.
pub fn run() -> Result<()> {
    let config = Config::load().context("loading x2x configuration")?;
    let (report, violations) = render(&config);
    print!("{report}");
    anyhow::ensure!(
        violations.is_empty(),
        "configuration has {} path problem(s)",
        violations.len()
    );
    Ok(())
}

/// Returns a report and all policy/type violations without creating paths.
pub fn render(config: &Config) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut violations = Vec::new();
    line!(
        out,
        "config file   {}",
        config
            .source
            .as_ref()
            .map_or_else(|| "(none)".to_owned(), |path| path.display().to_string())
    );
    append_path(
        &mut out,
        &mut violations,
        "game_dir",
        config.game_dir.as_deref(),
    );
    append_path(
        &mut out,
        &mut violations,
        "cache_dir",
        Some(&config.cache_dir),
    );
    append_path(
        &mut out,
        &mut violations,
        "data_dir",
        Some(&config.data_dir),
    );
    for title in &config.test_titles {
        append_path(&mut out, &mut violations, "test_title", Some(title));
    }
    for path in config
        .game_dir
        .iter()
        .chain(&config.test_titles)
        .chain([&config.cache_dir, &config.data_dir])
    {
        if let Err(error) = ensure_outside_repo(path) {
            let message = format!("{}: {error}", path.display());
            violations.push(message.clone());
            line!(out, "POLICY VIOLATION: {message}");
        }
    }
    if violations.is_empty() {
        line!(out, "path policy   ok");
    }
    (out, violations)
}

fn append_path(out: &mut String, violations: &mut Vec<String>, label: &str, path: Option<&Path>) {
    let Some(path) = path else {
        line!(out, "{label:<14} (not set)");
        return;
    };
    let status = match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => String::new(),
        Ok(_) => {
            violations.push(format!("{}: not a directory", path.display()));
            "  (not a directory)".to_owned()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            "  (does not exist)".to_owned()
        }
        Err(error) => {
            violations.push(format!("{}: {error}", path.display()));
            format!("  (unreadable: {error})")
        }
    };
    line!(out, "{label:<14} {}{status}", path.display());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn unset_game_directory_is_reported_without_being_a_violation() {
        let config = Config {
            game_dir: None,
            cache_dir: std::env::temp_dir().join("x2x-cli-synthetic-cache"),
            data_dir: std::env::temp_dir().join("x2x-cli-synthetic-data"),
            test_titles: Vec::new(),
            source: Some(PathBuf::from("synthetic.toml")),
        };
        let (report, violations) = render(&config);
        assert!(violations.is_empty(), "{violations:?}");
        assert!(report.contains("config file   synthetic.toml"));
        assert!(report.contains("game_dir       (not set)"));
        assert!(report.contains("path policy   ok"));
    }

    #[test]
    fn paths_inside_the_repository_are_reported_as_policy_violations() {
        let inside = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("cache");
        let config = Config {
            game_dir: None,
            cache_dir: inside.clone(),
            data_dir: std::env::temp_dir().join("x2x-cli-synthetic-outside-data"),
            test_titles: Vec::new(),
            source: None,
        };
        let (report, violations) = render(&config);
        assert_eq!(violations.len(), 1);
        assert!(report.contains("POLICY VIOLATION:"));
        assert!(report.contains(&inside.display().to_string()));
        assert!(!report.contains("path policy   ok"));
    }
}
