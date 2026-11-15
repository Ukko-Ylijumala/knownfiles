// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! knownfiles: the vendor data database, API and cache behind wp-scanner,
//! the malware scanner and friends.

mod archive;
mod cli;
mod hash;
mod sidecar;

use std::process::ExitCode;

use anyhow::{Result, bail};
use clap::Parser;

use crate::cli::{Cli, Cmd};
use crate::sidecar::{Layout, Totals};

fn main() -> Result<ExitCode> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Sidecar { paths, force, compact } => {
            let layout = if compact { Layout::Compact } else { Layout::Pretty };
            let Totals { written, kept, failed } = sidecar::run(&paths, force, layout)?;
            eprintln!("{written} written, {kept} kept, {failed} failed");
            Ok(if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        // The rest is not built yet: docs/plan.md has the order of work.
        other => bail!("{other:?}: not implemented yet"),
    }
}
