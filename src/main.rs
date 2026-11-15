// Copyright (c) 2026 Mikko Tanner. All rights reserved.

//! knownfiles: the vendor data database, API and cache behind wp-scanner,
//! the malware scanner and friends.

mod cli;

use anyhow::{Result, bail};
use clap::Parser;

use crate::cli::Cli;

fn main() -> Result<()> {
    let cli = Cli::parse();
    // Nothing is built yet: docs/plan.md has the order of work.
    bail!("{:?}: not implemented yet", cli.cmd)
}
