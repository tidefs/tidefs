// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::process;
use tidefs_vfs_engine::LivePoolAdminArg;

#[derive(clap::Args, Debug)]
pub struct Args {
    /// Original attached POOL/VOLUME, not a local device path.
    target: String,
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Subcommand, Debug)]
enum Action {
    /// Observe the selected directory and attachment instance.
    Status,
    /// Select an existing private absolute directory on a filesystem with fs-verity.
    Configure {
        directory: String,
        #[arg(long)]
        instance: String,
    },
    /// Move raw allocations from one logical 1 MiB chunk into a local pack.
    Move {
        chunk: u64,
        #[arg(long)]
        instance: String,
        /// Publish moved data as separate verified 4 KiB ranges in one pack.
        #[arg(long)]
        page_ranges: bool,
    },
    /// Coalesce the packed ranges of one logical 1 MiB chunk.
    Coalesce {
        chunk: u64,
        #[arg(long)]
        instance: String,
    },
    /// Retire an unreachable pack by its 64-digit hexadecimal custody name.
    Retire {
        key: String,
        #[arg(long)]
        instance: String,
    },
}

impl Args {
    pub(super) fn run(self) -> ! {
        let _guard = super::super::authz::require_local_only("block local-packs");
        let target = match crate::parser::parse_dataset_target(&self.target) {
            Ok(target) => target,
            Err(error) => {
                eprintln!("tidefsctl block local-packs: {error}");
                process::exit(2);
            }
        };
        use LivePoolAdminArg::{String as Text, U64};
        let mut args = super::super::live_owner::live_admin_args([("volume", Text(target.dataset))]);
        let action = match self.action {
            Action::Status => "status",
            Action::Configure { directory, instance } => {
                args.0.insert("directory".into(), Text(directory));
                args.0.insert("instance".into(), Text(instance));
                "configure"
            }
            Action::Move { chunk, instance, page_ranges } => {
                args.0.insert("chunk".into(), U64(chunk));
                args.0.insert("instance".into(), Text(instance));
                if page_ranges { "move-pages" } else { "move" }
            }
            Action::Coalesce { chunk, instance } => {
                args.0.insert("chunk".into(), U64(chunk));
                args.0.insert("instance".into(), Text(instance));
                "coalesce"
            }
            Action::Retire { key, instance } => {
                args.0.insert("key".into(), Text(key));
                args.0.insert("instance".into(), Text(instance));
                "retire"
            }
        };
        args.0.insert("action".into(), Text(action.into()));
        super::super::live_owner::route_unique_reachable_owner_with_format_and_args(
            "block", "local-packs", &target.pool, self.json, args,
        )
    }
}
