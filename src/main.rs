// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! knownfiles: the vendor data database, API and cache behind wp-scanner,
//! the malware scanner and friends.

mod archive;
mod check;
mod cli;
mod config;
mod db;
mod export;
mod fetch;
mod hash;
mod identify;
mod import;
mod ingest;
mod lookup;
mod queue;
mod serve;
mod sidecar;
mod store;
mod token;
mod upstream;

use std::io::{self, BufWriter};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Parser;
use knownfiles_model::{KeyError, ReleaseKey, Source};
use sqlx::PgPool;
use tokio::runtime::Runtime;

use crate::archive::Limits;
use crate::check::Verdict;
use crate::cli::{Cli, Cmd, QueueCmd, ReleaseArgs, TokenCmd};
use crate::config::Config;
use crate::export::{Exported, Selection};
use crate::ingest::Outcome;
use crate::sidecar::Layout;
use crate::store::{DirStore, Store};
use crate::upstream::Upstream;

/// The exit code of a run in which `failed` things failed.
fn exit_of(failed: usize) -> ExitCode {
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// What a command works with, as the configuration names it.
struct Opened {
    pool: PgPool,
    store: Arc<dyn Store>,
    upstream: Upstream,
    /// What an archive may hold.
    limits: Limits,
    /// The pause between two requests to an upstream.
    pause: Duration,
    /// Where the API listens.
    listen: SocketAddr,
}

impl ReleaseArgs {
    fn key(&self) -> Result<ReleaseKey, KeyError> {
        ReleaseKey::new(self.ecosystem, self.kind, &self.slug, &self.version, &self.variant)
    }
}

/// The database, the store and the upstreams the configuration at `path` names.
async fn open(path: &Path) -> Result<Opened> {
    let config = Config::load(path)?;
    let pool: PgPool = db::connect(&config.database.url).await?;
    Ok(Opened {
        pool,
        store: Arc::new(DirStore::open(&config.store.root)?),
        upstream: Upstream::new(&config.fetch)?,
        limits: config.ingest.limits(),
        pause: Duration::from_secs(config.fetch.delay_seconds),
        listen: config.serve.listen,
    })
}

/// A recorded release's line: `{key}: revision N, M files`, or that it was there.
fn show(key: &ReleaseKey, outcome: Outcome) {
    match outcome {
        Outcome::Ingested(done) => println!("{key}: revision {}, {} files", done.revision, done.files),
        Outcome::Kept(done) => println!("{key}: kept, this archive is its revision {}", done.revision),
    }
}

/// The commands that work on the database, with the configuration at `config`.
async fn run(cmd: Cmd, config: &Path) -> Result<ExitCode> {
    match cmd {
        Cmd::Migrate => {
            let loaded = Config::load(config)?;
            let pool: PgPool = db::connect(&loaded.database.url).await?;
            let count: usize = db::migrate(&pool).await?;
            eprintln!("the schema is up to date ({count} migrations)");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ingest { release, file } => {
            let key: ReleaseKey = release.key()?;
            let Opened { pool, store, upstream, limits, .. } = open(config).await?;
            let (outcome, skipped) = match file {
                Some(file) => {
                    let (outcome, contents) =
                        ingest::ingest_file(&pool, store, &key, Source::Import, &file, limits).await?;
                    (outcome, contents.skipped)
                }
                None => {
                    let Some(fetched) = fetch::release(&pool, store, &upstream, limits, &key).await? else {
                        bail!("{key}: the upstream has no such release");
                    };
                    let Verdict { checked, note } = fetched.verdict;
                    let note: String = note.map(|note| format!(": {note}")).unwrap_or_default();
                    eprintln!("{key}: against the published checksums: {checked}{note}");
                    (fetched.outcome, fetched.skipped)
                }
            };
            for skipped in &skipped {
                eprintln!("{key}: left out: {skipped}");
            }
            show(&key, outcome);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Import { dir } => {
            let Opened { pool, store, limits, .. } = open(config).await?;
            let totals = import::run(&pool, store, limits, &dir).await?;
            let import::Totals { ingested, kept, failed } = totals;
            eprintln!("{ingested} ingested, {kept} kept, {failed} failed");
            Ok(exit_of(failed))
        }
        Cmd::Queue { cmd: QueueCmd::Add { release } } => {
            let key: ReleaseKey = release.key()?;
            let Opened { pool, upstream, .. } = open(config).await?;
            if upstream.archive_url(&key).is_none() {
                bail!("no upstream is known for {key}");
            }
            println!("{key}: {}", queue::ask(&pool, &key).await?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Queue { cmd: QueueCmd::List } => {
            let Opened { pool, .. } = open(config).await?;
            for job in queue::list(&pool).await? {
                let error: String = job.last_error.map(|e| format!(": {e}")).unwrap_or_default();
                println!("{}: {}, {} attempts{error}", job.key, job.state, job.attempts);
            }
            let counts: Vec<String> =
                queue::counts(&pool).await?.iter().map(|(state, n)| format!("{n} {state}")).collect();
            eprintln!("{}", if counts.is_empty() { "nothing was asked for".to_string() } else { counts.join(", ") });
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Queue { cmd: QueueCmd::Run } => {
            let Opened { pool, store, upstream, limits, pause, .. } = open(config).await?;
            let fetch::Totals { done, unpublished, failed } =
                fetch::work(&pool, store, &upstream, limits, pause).await?;
            eprintln!("{done} fetched, {unpublished} not published, {failed} failed");
            Ok(exit_of(failed))
        }
        Cmd::Queue { cmd: QueueCmd::Retry { release: Some(release), .. } } => {
            let key: ReleaseKey = release.key()?;
            let Opened { pool, .. } = open(config).await?;
            if !queue::retry(&pool, &key).await? {
                bail!("{key}: has no job that was given up on or found not published");
            }
            println!("{key}: {}", queue::State::Pending);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Queue { cmd: QueueCmd::Retry { release: None, failed } } => {
            if !failed {
                bail!("queue retry: name a release, or say --failed for every job that was given up on");
            }
            let Opened { pool, .. } = open(config).await?;
            eprintln!("{} jobs are due again", queue::retry_failed(&pool).await?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Check { again } => {
            let Opened { pool, upstream, pause, .. } = open(config).await?;
            let check::Totals { matched, subset, differed, unpublished, failed } =
                check::run(&pool, &upstream, pause, again).await?;
            eprintln!(
                "{matched} matched, {subset} a subset, {differed} differed, \
                 {unpublished} without checksums, {failed} failed"
            );
            Ok(exit_of(failed))
        }
        Cmd::Digests { out, ecosystem, kind, with_differed } => {
            let Opened { pool, .. } = open(config).await?;
            let selection = Selection { ecosystems: ecosystem, kinds: kind, differed: with_differed };
            let Exported { digests, releases, left_out } = match &out {
                Some(path) => export::digests_to(&pool, &selection, path).await?,
                None => export::digests(&pool, &selection, &mut BufWriter::new(io::stdout().lock())).await?,
            };
            let left_out: String = match left_out {
                0 => String::new(),
                n => format!(" ({n} that differed from their upstream's checksums left out)"),
            };
            eprintln!("{digests} digests of {releases} releases{left_out}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Serve => {
            let Opened { pool, store, upstream, limits, pause, listen } = open(config).await?;
            serve::run(listen, pool, store, upstream, limits, pause).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Token { cmd: TokenCmd::Add { label } } => {
            let Opened { pool, .. } = open(config).await?;
            let token: String = token::add(&pool, &label).await?;
            eprintln!("the token of {label}, shown this once:");
            println!("{token}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Token { cmd: TokenCmd::List } => {
            let Opened { pool, .. } = open(config).await?;
            let listed: Vec<token::Listed> = token::list(&pool).await?;
            for token::Listed { label, created, last_used, revoked } in &listed {
                let used: String = match last_used {
                    Some(at) => format!("last used {at}"),
                    None => "never used".to_string(),
                };
                let revoked: String = revoked.as_ref().map(|at| format!(", revoked {at}")).unwrap_or_default();
                println!("{label}: made {created}, {used}{revoked}");
            }
            if listed.is_empty() {
                eprintln!("no token has been made");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Token { cmd: TokenCmd::Revoke { label } } => {
            let Opened { pool, .. } = open(config).await?;
            if !token::revoke(&pool, &label).await? {
                bail!("{label}: has no token in use");
            }
            eprintln!("{label}: its token is revoked");
            Ok(ExitCode::SUCCESS)
        }
        // the one command that needs no database is run before this
        Cmd::Sidecar { .. } => bail!("sidecar: not a command of the database"),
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
        cmd => {
            let config: PathBuf = Config::locate(cli.config.as_deref())?;
            Runtime::new()?.block_on(run(cmd, &config))
        }
    }
}
