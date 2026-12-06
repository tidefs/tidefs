// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::BTreeMap;

/// Interpretation of guest file-status flags, selected by the trusted caller.
/// Never infer the guest ABI from the backend CPU or a FUSE request.
#[derive(Copy, Clone, Default)]
pub enum GuestOpenAbi {
    #[default]
    Strict,
    LinuxArm64,
}
impl GuestOpenAbi {
    pub(super) fn normalize(self, flags: u32) -> u32 {
        let abi = self;
        include!("guest-open-flags.inc")
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Regular(u64),
    RootDir,
}
#[derive(Default)]
pub(super) struct Handles {
    pub(super) abi: GuestOpenAbi,
    last: u64,
    rows: BTreeMap<u64, Kind>,
}
impl Handles {
    pub(super) fn open(
        &mut self,
        owner: (u32, u32),
        request_owner: (u32, u32),
        node: u64,
        flags: u32,
        extra: u32,
        refs: u64,
    ) -> Result<u64, i32> {
        let flags = self.abi.normalize(flags);
        let denied: Option<i32> = include!("open-gate.inc");
        if let Some(errno) = denied {
            return Err(errno);
        }
        self.register(Kind::Regular(node))
    }
    pub(super) fn dir_mask(&self) -> u32 {
        let abi = self.abi;
        include!("dir-flags.inc")
    }
    pub(super) fn open_dir(
        &mut self,
        owner: (u32, u32),
        request_owner: (u32, u32),
        node: u64,
        flags: u32,
        extra: u32,
    ) -> Result<u64, i32> {
        let mask = self.dir_mask();
        let denied: Option<i32> = include!("dir-open.inc");
        if let Some(errno) = denied {
            return Err(errno);
        }
        self.register(Kind::RootDir)
    }
    fn register(&mut self, kind: Kind) -> Result<u64, i32> {
        let slots = self.rows.len();
        let limit = 128;
        let last = self.last;
        let h = include!("open-next.inc").ok_or(24)?;
        self.rows.insert(h, kind);
        self.last = h;
        Ok(h)
    }
    pub(super) fn holds(&self, node: u64, fh: u64) -> bool {
        self.rows.get(&fh) == Some(&Kind::Regular(node))
    }
    pub(super) fn holds_dir(&self, node: u64, fh: u64) -> bool {
        node == 1 && self.rows.get(&fh) == Some(&Kind::RootDir)
    }
    pub(super) fn release_dir(&mut self, node: u64, fh: u64) -> Result<(), i32> {
        if !self.holds_dir(node, fh) {
            return Err(9);
        }
        self.rows.remove(&fh);
        Ok(())
    }
    pub(super) fn release(&mut self, node: u64, fh: u64) -> Result<(), i32> {
        if !self.holds(node, fh) {
            return Err(9);
        }
        self.rows.remove(&fh);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn final_handle_can_be_released_but_never_reissued() {
        let mut t = Handles {
            last: u64::MAX - 1,
            ..Handles::default()
        };
        assert_eq!(t.open((1, 2), (1, 2), 8, 0, 0, 1), Ok(u64::MAX));
        assert_eq!(t.release(8, u64::MAX), Ok(()));
        assert_eq!(t.open((1, 2), (1, 2), 8, 0, 0, 1), Err(24));
        assert!(t.rows.is_empty());
    }
}
