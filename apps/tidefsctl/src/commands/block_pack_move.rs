// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use clap::Subcommand;
use rustix::fs::{open, Mode, OFlags};
use std::{fs::File, io, os::unix::fs::FileTypeExt, path::PathBuf};
#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(subcommand)]
    action: Action,
}
#[derive(Subcommand, Debug)]
enum Action {
    /// Inspect the current registration, job epoch, active inode and last result.
    Status { device: PathBuf },
    /// Queue a move to an independently sealed exact replica (does not unlink).
    Submit {
        device: PathBuf,
        replica: PathBuf,
        #[arg(long,value_parser=super::super::pool::canonical_id)]
        instance: [u8; 16],
        #[arg(long)]
        epoch: u64,
    },
}
impl Args {
    pub(super) fn run(self) -> io::Result<()> {
        use tidefs_linux_fsverity::pack_move;
        let file = File::open(match &self.action {
            Action::Status { device } | Action::Submit { device, .. } => device,
        })?;
        if !file.metadata()?.file_type().is_block_device() {
            return Err(io::Error::other("expected a native block device"));
        }
        match self.action {
            Action::Status { .. } => {
                let s = pack_move::status(&file)?;
                let id = s
                    .instance
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>();
                let phase = if s.busy { "running" } else { "idle" };
                println!(
                    "instance={id} epoch={} phase={phase} publishes={} device={}:{} inode={} sectors={} last_errno={}",
                    s.epoch, s.publishes, s.device >> 20, s.device & 0xfffff,
                    s.inode, s.sectors, -i64::from(s.last_error),
                );
            }
            Action::Submit {
                replica,
                instance,
                epoch,
                ..
            } => {
                let replica = File::from(open(
                    replica,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )?);
                pack_move::submit(&file, &replica, instance, epoch)?;
                println!("queued native pack move; use status to check publication");
            }
        }
        Ok(())
    }
}
