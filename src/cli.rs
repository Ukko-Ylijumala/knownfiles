// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! The command line: the server, and the commands that feed and tend its database.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};
use knownfiles_model::{Ecosystem, Kind};

/// The vendor data database, API and cache.
#[derive(Debug, Parser)]
#[command(version, about, long_about = None)]
pub struct Cli {
    /// The configuration file
    #[arg(short, long, value_name = "FILE", default_value = "config.yaml", global = true)]
    pub config: PathBuf,

    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Debug, Subcommand)]
pub enum Cmd {
    /// Run the API and the fetch worker
    Serve,

    /// Read one release into the database and the store, from the upstream or from FILE
    Ingest {
        #[command(flatten)]
        release: ReleaseArgs,

        /// A local archive instead of the upstream's
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
    },

    /// The releases asked of the upstreams
    Queue {
        #[command(subcommand)]
        cmd: QueueCmd,
    },

    /// Hold every unchecked release against the checksums its upstream publishes
    Check {
        /// Also the releases that did not match when they were checked
        #[arg(long)]
        again: bool,
    },

    /// Read a directory of release archives into the database and the store: DIR's
    /// subdirectories wp-core, wp-plugins, wp-themes, composer, drupal and apps
    Import {
        #[arg(value_name = "DIR")]
        dir: PathBuf,
    },

    /// Write the BLAKE3 digest of every content the releases hold, ascending, a digest a
    /// line between a header and a count: what an allowlist of known files is built from.
    /// A release that differed from its upstream's checksums is left out
    Digests {
        /// Write to FILE, whole or not at all, instead of standard output
        #[arg(short, long, value_name = "FILE")]
        out: Option<PathBuf>,

        /// Only the releases of this ecosystem; repeatable
        #[arg(long, value_name = "ECOSYSTEM")]
        ecosystem: Vec<Ecosystem>,

        /// Only the releases of this kind; repeatable
        #[arg(long, value_name = "KIND")]
        kind: Vec<Kind>,

        /// Also the releases whose files differed from the checksums their upstream publishes
        #[arg(long)]
        with_differed: bool,
    },

    /// Write a manifest (<archive>.manifest.json) beside each release archive: its files,
    /// their sizes and digests, readable without opening the archive
    Sidecar {
        /// Archives, or directories searched for them (.zip, .tar.gz, .tgz)
        #[arg(required = true, value_name = "PATH")]
        paths: Vec<PathBuf>,

        /// Write again where a manifest exists already
        #[arg(long)]
        force: bool,

        /// Write the JSON on one line instead of indented (with --force, also over what exists)
        #[arg(long)]
        compact: bool,
    },

    /// Bring the database's schema up to date
    Migrate,

    /// The API's tokens
    Token {
        #[command(subcommand)]
        cmd: TokenCmd,
    },
}

/// A release's key as arguments.
#[derive(Debug, Args)]
pub struct ReleaseArgs {
    pub ecosystem: Ecosystem,
    pub kind: Kind,
    pub slug: String,
    pub version: String,

    /// The locale of a localized build
    #[arg(long, value_name = "LOCALE", default_value = "")]
    pub variant: String,
}

#[derive(Debug, Subcommand)]
pub enum QueueCmd {
    /// Ask for a release: it is fetched when the queue is next run
    Add {
        #[command(flatten)]
        release: ReleaseArgs,
    },
    /// The jobs that are not done, and how many there are of each state
    List,
    /// Fetch what is due, one release after another, and stop when nothing is
    Run,
    /// Make due again what was given up on or found not published: one release, or
    /// with --failed every job that was given up on
    Retry {
        #[command(flatten)]
        release: Option<ReleaseArgs>,

        /// Every job that was given up on
        #[arg(long, conflicts_with = "ReleaseArgs")]
        failed: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum TokenCmd {
    /// Make a token for a client and print it, once
    Add { label: String },
    /// The tokens' labels and dates
    List,
    /// Stop accepting a client's token
    Revoke { label: String },
}
