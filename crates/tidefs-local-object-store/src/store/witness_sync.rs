// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::RawPositionedIo;
use std::{fs::File, io, sync::Arc};

pub(crate) mod process;

// Private carrier trial. `File` is the already admitted member, not opened
// from a path. No Store or pending selector state leaves the owner.
pub(crate) struct WitnessSyncJob {
    member: File,
    attempt: Arc<()>,
}

pub(crate) struct WitnessSyncReturn {
    attempt: Arc<()>,
    result: io::Result<()>,
}

impl WitnessSyncJob {
    pub(crate) fn retain(member: &File) -> io::Result<Self> {
        Ok(Self {
            member: member.try_clone()?,
            attempt: Arc::new(()),
        })
    }

    pub(crate) fn run(self) -> WitnessSyncReturn {
        self.run_with(|member| RawPositionedIo::SingleAttempt.sync_data(member))
    }

    // Keep fault injection within the actual syscall interval in the trial.
    pub(crate) fn run_with(self, sync: impl FnOnce(&File) -> io::Result<()>) -> WitnessSyncReturn {
        let Self { member, attempt } = self;
        let result = sync(&member);
        drop(member);
        WitnessSyncReturn { attempt, result }
    }

    pub(super) fn settle(
        self,
        execute: impl FnOnce(Self) -> Option<WitnessSyncReturn>,
    ) -> io::Result<()> {
        let expected = Arc::clone(&self.attempt);
        let returned = execute(self)
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "member sync result lost"))?;
        if !Arc::ptr_eq(&expected, &returned.attempt) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "member sync result belongs to another attempt"));
        }
        returned.result
    }
}
