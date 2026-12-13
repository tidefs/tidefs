// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::Error;
use std::sync::{Arc, atomic::{AtomicU64, Ordering::Relaxed}};

#[derive(Debug)]
pub(super) struct Lease {
    pub(super) _attachment: Option<Charge>,
    #[cfg(target_os = "linux")]
    pub(super) _node: Option<super::node_custody::Lease>,
}

#[derive(Debug)]
pub(super) struct Budget {
    limit: u64,
    used: AtomicU64,
    peak: AtomicU64,
}

impl Budget {
    pub(super) fn new(limit: u64) -> Self {
        Self { limit, used: 0.into(), peak: 0.into() }
    }

    pub(super) fn reserve(self: &Arc<Self>, bytes: u64) -> Result<Charge, Error> {
        let limit = self.limit;
        let before = self.used.fetch_update(Relaxed, Relaxed, |used| {
            include!("pack_custody_admit.in")
        }).map_err(|_| Error::PackCustodyFull)?;
        self.peak.fetch_max(before + bytes, Relaxed);
        Ok(Charge { budget: Arc::clone(self), bytes })
    }

    pub(super) fn peak(&self) -> u64 {
        self.peak.load(Relaxed)
    }
}

#[derive(Debug)]
pub(super) struct Charge {
    budget: Arc<Budget>,
    bytes: u64,
}

impl Drop for Charge {
    fn drop(&mut self) {
        debug_assert!(self.budget.used.load(Relaxed) >= self.bytes);
        self.budget.used.fetch_sub(self.bytes, Relaxed);
    }
}
