// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The configuration file: where the database is, where the store keeps its files,
//! how the upstreams are asked, and what an archive may hold.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::archive::Limits;

/// How the fetcher names itself to an upstream, unless the configuration says otherwise.
const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
/// The pause between two requests to an upstream, in seconds.
const DELAY_SECONDS: u64 = 2;
/// wordpress.org's hosts: the archives and published plugin checksums, and the API.
const WORDPRESS_DOWNLOADS: &str = "https://downloads.wordpress.org";
const WORDPRESS_API: &str = "https://api.wordpress.org";
/// Where the API listens unless told otherwise: this host only, for a proxy in front of it.
const LISTEN_PORT: u16 = 8437;
/**
What an archive may hold unless told otherwise. Several times the
largest release seen so far (25,409 entries, 245 MiB unpacked, a file
of 22 MiB, 9.6 times its size), and far below what an archive made to
exhaust its reader unpacks to.
*/
const MAX_ENTRIES: u64 = 100_000;
const MAX_UNPACKED_MIB: u64 = 2048;
const MAX_ENTRY_MIB: u64 = 256;
const MAX_RATIO: u64 = 100;
const MIB: u64 = 1024 * 1024;
/// The configuration files looked for when none is named, in this order: the one in the
/// current directory (a checkout's), then the one the Debian package installs.
const CONFIG_FILES: [&str; 2] = ["config.yaml", "/etc/knownfiles/config.yaml"];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub database: DatabaseConfig,
    pub store: StoreConfig,
    #[serde(default)]
    pub fetch: FetchConfig,
    #[serde(default)]
    pub ingest: IngestConfig,
    #[serde(default)]
    pub serve: ServeConfig,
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

/// Fetching from the upstreams. Every key has a default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct FetchConfig {
    /// What the fetcher calls itself in its requests.
    pub user_agent: String,
    /// The pause between two requests to an upstream.
    pub delay_seconds: u64,
    /// The base URLs of wordpress.org's hosts, for a mirror or a test.
    pub wordpress_downloads: String,
    pub wordpress_api: String,
}

/// What an archive may hold and still be read, fetched or local. Every key has a default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct IngestConfig {
    /// The most entries, of any kind.
    pub max_entries: u64,
    /// The most all its files unpack to, in MiB.
    pub max_unpacked_mib: u64,
    /// The most one file unpacks to, in MiB.
    pub max_entry_mib: u64,
    /// The most times its own size it unpacks to.
    pub max_ratio: u64,
}

/// The API. Every key has a default.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ServeConfig {
    /// The address and port the API listens on. Plain HTTP: TLS is a proxy's in front of it.
    pub listen: SocketAddr,
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self { listen: SocketAddr::from((Ipv4Addr::LOCALHOST, LISTEN_PORT)) }
    }
}

impl Default for IngestConfig {
    fn default() -> Self {
        Self {
            max_entries: MAX_ENTRIES,
            max_unpacked_mib: MAX_UNPACKED_MIB,
            max_entry_mib: MAX_ENTRY_MIB,
            max_ratio: MAX_RATIO,
        }
    }
}

impl IngestConfig {
    /// The limits as a reading of an archive takes them.
    pub fn limits(&self) -> Limits {
        Limits {
            entries: self.max_entries,
            unpacked: self.max_unpacked_mib.saturating_mul(MIB),
            entry: self.max_entry_mib.saturating_mul(MIB),
            ratio: self.max_ratio,
        }
    }
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            user_agent: USER_AGENT.to_string(),
            delay_seconds: DELAY_SECONDS,
            wordpress_downloads: WORDPRESS_DOWNLOADS.to_string(),
            wordpress_api: WORDPRESS_API.to_string(),
        }
    }
}

impl Config {
    /// The configuration file to read: `given`, or else the first of [CONFIG_FILES] there is.
    pub fn locate(given: Option<&Path>) -> Result<PathBuf> {
        locate_among(given, &CONFIG_FILES)
    }

    /// Read the configuration at `path`.
    pub fn load(path: &Path) -> Result<Self> {
        let text: String = fs::read_to_string(path)
            .with_context(|| format!("reading the configuration {}", path.display()))?;
        serde_yaml::from_str(&text)
            .with_context(|| format!("the configuration {}", path.display()))
    }
}

/// `given`, or else the first of `candidates` that is a file.
fn locate_among(given: Option<&Path>, candidates: &[&str]) -> Result<PathBuf> {
    if let Some(given) = given {
        return Ok(given.to_path_buf());
    }
    candidates.iter().map(PathBuf::from).find(|path| path.is_file()).with_context(|| {
        format!("no configuration: none of {} is there, and --config names none", candidates.join(", "))
    })
}

/* ===== tests ===== */

#[cfg(test)]
mod tests {
    use super::*;

    /// The example beside the crate must stay a configuration that loads.
    const EXAMPLE: &str = include_str!("../config.example.yaml");

    /// A named file is taken as it is; otherwise the first candidate there is, in order.
    #[test]
    fn the_configuration_named_or_the_first_there_is() {
        let scratch = tempfile::tempdir().unwrap();
        let (local, system) = (scratch.path().join("config.yaml"), scratch.path().join("etc.yaml"));
        let candidates = [local.to_str().unwrap(), system.to_str().unwrap()];
        let named = Path::new("elsewhere.yaml");
        assert_eq!(locate_among(Some(named), &candidates).unwrap(), named, "named, even if not there");
        let none: String = locate_among(None, &candidates).unwrap_err().to_string();
        assert!(none.contains("config.yaml") && none.contains("etc.yaml"), "{none}");
        fs::write(&system, "").unwrap();
        assert_eq!(locate_among(None, &candidates).unwrap(), system);
        fs::write(&local, "").unwrap();
        assert_eq!(locate_among(None, &candidates).unwrap(), local);
    }

    #[test]
    fn the_example_loads_and_a_stray_key_is_refused() {
        let config: Config = serde_yaml::from_str(EXAMPLE).unwrap();
        assert!(config.database.url.starts_with("postgres://"));
        assert!(config.store.root.is_absolute());
        // the example spells the defaults out
        assert_eq!(config.fetch, FetchConfig::default());
        assert_eq!(config.ingest, IngestConfig::default());
        assert_eq!(config.serve, ServeConfig::default());
        let limits: Limits = config.ingest.limits();
        assert_eq!((limits.entries, limits.unpacked, limits.entry, limits.ratio), (100_000, 1 << 31, 1 << 28, 100));
        let stray: String = format!("{EXAMPLE}\nlisten: 127.0.0.1:1\n");
        assert!(serde_yaml::from_str::<Config>(&stray).is_err());
    }
}
