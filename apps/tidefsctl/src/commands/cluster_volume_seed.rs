// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Operator admission for copying a canonical block volume seed.

use super::{bad, export, import, inspect_seed, SeedReport};
use crate::{commands::authz::require_local_only, parser::DatasetTarget};
use std::{
    io::{self, Write},
    path::PathBuf,
};
use tidefs_pool_import::seed_copy::{copy_seed, SeedInstallMode};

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
    /// Dedicated whole Linux block device of the same size (no symlink)
    #[arg(long)]
    target_device: PathBuf,
    /// Verify the exact payload and finish or confirm an interrupted installation
    #[arg(long)]
    resume: bool,
}

pub(in crate::commands) fn install(args: InstallArgs) -> io::Result<()> {
    let guard = require_local_only("cluster volume-install-seed");
    let expected = SeedReport::read(&args.seed_report)?;
    let report = serde_json::to_string(&expected).map_err(io::Error::other)?;
    copy_seed(
        &guard,
        &args.source,
        &args.target_device,
        if args.resume {
            SeedInstallMode::Resume
        } else {
            SeedInstallMode::Blank
        },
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
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{report}")
        .and_then(|()| stdout.flush())
        .map_err(|error| io::Error::other(format!(
            "seed installed on {}; could not deliver its report to stdout: {error}; before enrollment, rerun with --resume using the same source, trusted report, and target",
            args.target_device.display(),
        )))
}
