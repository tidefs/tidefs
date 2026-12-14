// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Assemble the same public manifest consumed by voters and writers.

use super::super::{
    volume_bundle::{publish, save},
    SeedReport,
};
use super::{bad, identity, load, Deployment, Endpoint, HolderConfig, Role, Seed, Validation, VoterConfig};
use crate::commands::authz::require_local_only;
use crate::parser::parse_dataset_path;
use std::{
    io,
    num::NonZeroU64,
    path::{Path, PathBuf},
};

#[derive(clap::Args, Debug)]
pub struct Args {
    /// New absolute bundle directory under an existing owner-only directory
    out: PathBuf,
    /// Volume name (the part after POOL/ in cluster volume-seed)
    #[arg(long, value_parser = parse_dataset_path)]
    volume: String,
    /// Trusted JSON report obtained from cluster volume-seed
    #[arg(long)]
    seed_report: PathBuf,
    /// Deployment CA certificate (public DER only)
    #[arg(long)]
    ca: PathBuf,
    /// Repeat once for each of slots 1, 2 and 3
    #[arg(long = "voter", required = true, num_args = 7, value_names = ["SLOT", "CONSENSUS_ADDR", "CONSENSUS_NAME", "CONSENSUS_CERT", "SERVICE_ADDR", "SERVICE_NAME", "SERVICE_CERT"])]
    voters: Vec<String>,
    /// Authorized writer holder ID and its public leaf certificate (repeatable)
    #[arg(long = "writer", required = true, num_args = 2, value_names = ["ID", "CERT"])]
    writers: Vec<String>,
    /// Authorized reader holder ID and its public leaf certificate (repeatable)
    #[arg(long = "reader", num_args = 2, value_names = ["ID", "CERT"])]
    readers: Vec<String>,
    /// Public certificate for the distinct block maintenance operator
    #[arg(long)]
    operator: Option<PathBuf>,
    /// Immutable per-dataset budget in 128 KiB managed-reader allowances (0 disables retention)
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=128))]
    peer_cache_slots: Option<u8>,
    /// Immutable per-dataset budget in 64 KiB disposable disk allowances
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=128))]
    peer_disk_slots: Option<u8>,
    /// Allow ordered disk surrender in a fresh enrollment. Older voters cannot join.
    #[arg(long, requires = "peer_disk_slots")]
    disk_surrender: bool,
}

const INCARNATION: NonZeroU64 = NonZeroU64::MIN;
const DEPLOYMENT: &str = "deployment.toml";

fn certificate(stage: &Path, source: &Path, name: String) -> io::Result<PathBuf> {
    let der = super::leaf(source)?;
    // Reject non-certificates before staging any bytes of the input.
    rustls::server::ParsedCertificate::try_from(&der).map_err(io::Error::other)?;
    save(stage, &name, der.as_ref(), 0o644)?;
    Ok(name.into())
}

fn endpoint(stage: &Path, row: &[String], file: String) -> io::Result<Endpoint> {
    Ok(Endpoint {
        address: row[0].parse().map_err(io::Error::other)?,
        name: row[1].clone(),
        incarnation: INCARNATION,
        certificate: certificate(stage, Path::new(&row[2]), file)?,
    })
}

pub(in crate::commands) fn run(args: Args) -> io::Result<()> {
    let _local = require_local_only("cluster volume-create-deployment");
    if args.voters.len() != 21 {
        return Err(bad("supply exactly three --voter rows"));
    }
    let mut voters = args.voters.chunks_exact(7).collect::<Vec<_>>();
    voters.sort_unstable_by_key(|row| row[0].as_str());
    if voters.iter().map(|row| row[0].as_str()).ne(["1", "2", "3"]) {
        return Err(bad("supply each of voter slots 1, 2 and 3 exactly once"));
    }
    let mut holders = args
        .writers
        .chunks_exact(2)
        .map(|row| (row, Role::Writer))
        .chain(args.readers.chunks_exact(2).map(|row| (row, Role::Reader)))
        .map(|(row, role)| Ok((identity(&row[0]).map_err(bad)?, role, Path::new(&row[1]))))
        .collect::<io::Result<Vec<_>>>()?;
    if holders.len() > 128 {
        return Err(bad("deployment accepts at most 128 holders"));
    }
    holders.sort_unstable_by_key(|row| row.0);
    if holders.windows(2).any(|rows| rows[0].0 == rows[1].0) {
        return Err(bad("duplicate deployment holder ID"));
    }
    let report = SeedReport::read(&args.seed_report)?;
    publish(&args.out, ".volume-deployment-", |stage| {
        let ca = certificate(stage, &args.ca, "ca.der".into())?;
        let mut rows = Vec::with_capacity(3);
        for (i, row) in voters.into_iter().enumerate() {
            let slot = i as u64 + 1;
            rows.push(VoterConfig {
                slot,
                consensus: endpoint(stage, &row[1..4], format!("voter-{slot}-consensus.der"))?,
                service: endpoint(stage, &row[4..7], format!("voter-{slot}-service.der"))?,
            });
        }
        let mut entries = Vec::with_capacity(holders.len());
        for (id, role, leaf) in holders {
            let id = crate::commands::pool::canonical_hex(id);
            let certificate = certificate(stage, leaf, format!("holder-{id}.der"))?;
            entries.push(HolderConfig {
                id,
                incarnation: INCARNATION,
                certificate,
                role,
            });
        }
        let deployment = Deployment {
            seed: Seed {
                volume: args.volume,
                pool_id: report.pool_id,
                dataset_id: report.dataset_id,
                root: report.root,
                volume_bytes: report.volume_bytes,
                peer_cache_slots: args.peer_cache_slots,
                peer_disk_slots: args.peer_disk_slots,
                disk_surrender: args.disk_surrender,
            },
            ca,
            voters: rows.try_into().map_err(|_| bad("expected three voters"))?,
            holders: entries,
            operator: args.operator.as_deref()
                .map(|path| certificate(stage, path, "operator.der".into()))
                .transpose()?,
        };
        let text = toml::to_string(&deployment).map_err(io::Error::other)?;
        save(stage, DEPLOYMENT, text.as_bytes(), 0o644)?;
        load(&stage.join(DEPLOYMENT))?.validate(stage, Validation::NewDeployment)?;
        Ok(())
    })?;
    println!("{}", args.out.join(DEPLOYMENT).display());
    Ok(())
}
