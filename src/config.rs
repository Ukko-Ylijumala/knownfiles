// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The configuration file: where the database is, where the store keeps its files,
//! and how the upstreams are asked.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

/// How the fetcher names itself to an upstream, unless the configuration says otherwise.
const USER_AGENT: &str = concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));
/// The pause between two requests to an upstream, in seconds.
const DELAY_SECONDS: u64 = 2;
/// wordpress.org's hosts: the archives and published plugin checksums, and the API.
const WORDPRESS_DOWNLOADS: &str = "https://downloads.wordpress.org";
const WORDPRESS_API: &str = "https://api.wordpress.org";
/// Where the API listens unless told otherwise: this host only, for a proxy in front of it.
const LISTEN_PORT: u16 = 8437;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub database: DatabaseConfig,
    pub store: StoreConfig,
    #[serde(default)]
    pub fetch: FetchConfig,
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
        // the example spells the defaults out
        assert_eq!(config.fetch, FetchConfig::default());
        assert_eq!(config.serve, ServeConfig::default());
        let stray: String = format!("{EXAMPLE}\nlisten: 127.0.0.1:1\n");
        assert!(serde_yaml::from_str::<Config>(&stray).is_err());
    }
}
