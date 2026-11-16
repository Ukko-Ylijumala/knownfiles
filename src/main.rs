// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! knownfiles: the vendor data database, API and cache behind wp-scanner,
//! the malware scanner and friends.

mod archive;
mod cli;
mod config;
mod db;
mod hash;
mod identify;
mod import;
mod ingest;
mod sidecar;
mod store;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Parser;
use knownfiles_model::{ReleaseKey, Source};
use sqlx::PgPool;
use tokio::runtime::Runtime;

use crate::cli::{Cli, Cmd};
use crate::config::Config;
use crate::ingest::Outcome;
use crate::sidecar::Layout;
use crate::store::{DirStore, Store};

/// The exit code of a run in which `failed` things failed.
fn exit_of(failed: usize) -> ExitCode {
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The database and the store the configuration at `path` names.
async fn open(path: &Path) -> Result<(PgPool, Arc<dyn Store>)> {
    let config = Config::load(path)?;
    let pool: PgPool = db::connect(&config.database.url).await?;
    Ok((pool, Arc::new(DirStore::open(&config.store.root)?)))
}

/// The commands that work on the database.
async fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::Migrate => {
            let config = Config::load(&cli.config)?;
            let pool: PgPool = db::connect(&config.database.url).await?;
            let count: usize = db::migrate(&pool).await?;
            eprintln!("the schema is up to date ({count} migrations)");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ingest { ecosystem, kind, slug, version, variant, file } => {
            let key = ReleaseKey::new(ecosystem, kind, &slug, &version, &variant)?;
            let Some(file) = file else {
                bail!("fetching from an upstream is not built yet: give the archive with --file");
            };
            let (pool, store) = open(&cli.config).await?;
            let (outcome, contents) =
                ingest::ingest_file(&pool, store, &key, Source::Import, &file).await?;
            for skipped in &contents.skipped {
                eprintln!("{key}: left out: {skipped}");
            }
            match outcome {
                Outcome::Ingested(done) => {
                    println!("{key}: revision {}, {} files", done.revision, done.files)
                }
                Outcome::Kept(done) => {
                    println!("{key}: kept, this archive is its revision {}", done.revision)
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Import { dir } => {
            let (pool, store) = open(&cli.config).await?;
            let totals = import::run(&pool, store, &dir).await?;
            let import::Totals { ingested, kept, failed } = totals;
            eprintln!("{ingested} ingested, {kept} kept, {failed} failed");
            Ok(exit_of(failed))
        }
        // The rest is not built yet: docs/plan.md has the order of work.
        other => bail!("{other:?}: not implemented yet"),
    }
}

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Sidecar { paths, force, compact } => {
            let layout = if compact { Layout::Compact } else { Layout::Pretty };
            let sidecar::Totals { written, kept, failed } = sidecar::run(&paths, force, layout)?;
            eprintln!("{written} written, {kept} kept, {failed} failed");
            Ok(exit_of(failed))
        }
        _ => Runtime::new()?.block_on(run(cli)),
    }
}
