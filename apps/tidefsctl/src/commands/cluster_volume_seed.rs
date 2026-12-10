// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Operator admission for copying a canonical block volume seed.

use super::{bad, export, import, inspect_seed, SeedReport};
use crate::{commands::authz::require_local_only, parser::DatasetTarget};
use rustix::fs::{open, Mode, OFlags};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(clap::Args, Debug)]
pub struct InstallArgs {
    /// Name of the exported seed volume, in POOL/NAME form
    #[arg(value_parser = crate::parser::parse_dataset_target)]
    target: DatasetTarget,
    /// Offline whole Linux block device or private regular seed image
    #[arg(long)]
    source: PathBuf,
    /// Trusted JSON report obtained from cluster volume-seed
    #[arg(long)]
    seed_report: PathBuf,
    /// Entirely blank whole Linux block device of the same size (no symlink)
    #[arg(long)]
    target_device: PathBuf,
}

fn read_report(path: &Path) -> io::Result<SeedReport> {
    const LIMIT: u64 = 4096;
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(bad("seed report must be a regular file"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(bad("seed report is too large"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

pub(in crate::commands) fn install(args: InstallArgs) -> io::Result<()> {
    let guard = require_local_only("cluster volume-install-seed");
    let expected = read_report(&args.seed_report)?;
    tidefs_pool_import::seed_copy::copy_seed(
        &guard,
        &args.source,
        &args.target_device,
        |path| {
            let devices = [path.to_path_buf()];
            let owner = import(&devices, true)?;
            let result = inspect_seed(&args.target, &devices, &owner).and_then(|actual| {
                if actual == expected {
                    Ok(())
                } else {
                    Err(bad("source does not exactly match the trusted seed report"))
                }
            });
            match result {
                Ok(()) => Ok(owner),
                Err(error) => {
                    export(owner)?;
                    Err(error)
                }
            }
        },
        export,
    )?;
    println!(
        "{}",
        serde_json::to_string(&expected).map_err(io::Error::other)?
    );
    Ok(())
}
