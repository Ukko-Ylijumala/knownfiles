// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The configuration file: where the database is and where the store keeps its files.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub database: DatabaseConfig,
    pub store: StoreConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    /// A PostgreSQL URL.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreConfig {
    /// The directory contents and archives are kept under.
    pub root: PathBuf,
}

impl Config {
    /// Read the configuration at `path`.
    pub fn load(path: &Path) -> Result<Self> {
        let text: String = fs::read_to_string(path)
            .with_context(|| format!("reading the configuration {}", path.display()))?;
        serde_yaml::from_str(&text)
            .with_context(|| format!("the configuration {}", path.display()))
    }
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    /// The example beside the crate must stay a configuration that loads.
    const EXAMPLE: &str = include_str!("../config.example.yaml");

    #[test]
    fn the_example_loads_and_a_stray_key_is_refused() {
        let config: Config = serde_yaml::from_str(EXAMPLE).unwrap();
        assert!(config.database.url.starts_with("postgres://"));
        assert!(config.store.root.is_absolute());
        let stray: String = format!("{EXAMPLE}\nlisten: 127.0.0.1:1\n");
        assert!(serde_yaml::from_str::<Config>(&stray).is_err());
    }
}
