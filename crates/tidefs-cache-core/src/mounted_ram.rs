// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use nix::fcntl::{fcntl, FcntlArg};
use nix::libc;
use rustix::fs::{flock, open, openat2, FlockOperation, Mode, OFlags, ResolveFlags};
use rustix::io::Errno;

pub(super) enum Admission {
    Unconfigured,
    Full,
    Reserved(Reservation),
}

/// The slot and shared policy lock live until the last cache reference dies.
pub(super) struct Reservation {
    _slot: File,
    _policy: File,
}

const FLAGS: OFlags = OFlags::NOFOLLOW.union(OFlags::NONBLOCK).union(OFlags::CLOEXEC);
const PEER_BYTES: u64 = 128 * 1024;
const PEER_CELLS: libc::off_t = (crate::MOUNTED_READ_RAM_BYTES / PEER_BYTES) as libc::off_t;
pub(super) const RUNTIME_ANCHOR: &str = "/run";

fn trusted(file: &File, regular: bool) -> io::Result<std::fs::Metadata> {
    let meta = file.metadata()?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 || (regular && !meta.is_file()) {
        return Err(io::Error::other(
            "expected a root-owned cache policy entry not writable by group or others",
        ));
    }
    Ok(meta)
}

fn same_mount(parent: &File, name: &str, access: OFlags) -> rustix::io::Result<File> {
    // A bind mount can alias a different lock inode on the very same
    // filesystem. Resolve from the locked directory without crossing mounts.
    Ok(File::from(openat2(
        parent,
        name,
        FLAGS | access,
        Mode::empty(),
        ResolveFlags::NO_XDEV,
    )?))
}

fn policy_and_slots(anchor: &Path, access: OFlags) -> io::Result<Option<(File, Vec<File>)>> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY;
    let anchor = match open(anchor, FLAGS | flags, Mode::empty()) {
        Ok(fd) => File::from(fd),
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    trusted(&anchor, false)?;
    let runtime = match same_mount(&anchor, "tidefs", flags) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    trusted(&runtime, false)?;
    let policy = match same_mount(&runtime, "cache-ram", flags) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    trusted(&policy, false)?;
    flock(&policy, FlockOperation::NonBlockingLockShared)?;
    let limit = same_mount(&policy, "limit", OFlags::RDONLY)?;
    let meta = trusted(&limit, true)?;
    if meta.len() > 15 || meta.nlink() != 1 {
        return Err(io::Error::other("expected a cache RAM limit of at most 15 bytes with one name"));
    }
    let mut value = String::new();
    (&limit).take(16).read_to_string(&mut value)?;
    let count = value
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|n| *n <= 32)
        .ok_or_else(|| io::Error::other("expected cache RAM reservation count in 0..=32"))?;

    // Validate the entire roster even when the first slot is free.
    let mut slots = Vec::with_capacity(usize::from(count));
    for i in 0..count {
        let slot = same_mount(&policy, &format!("slot-{i}"), access)?;
        if trusted(&slot, true)?.nlink() != 1 {
            return Err(io::Error::other("cache RAM slot must have exactly one name"));
        }
        slots.push(slot);
    }
    Ok(Some((policy, slots)))
}

pub(super) fn reserve(anchor: &Path) -> io::Result<Admission> {
    let Some((policy, slots)) = policy_and_slots(anchor, OFlags::RDONLY)? else {
        return Ok(Admission::Unconfigured);
    };
    for slot in slots {
        match flock(&slot, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Admission::Reserved(Reservation { _slot: slot, _policy: policy })),
            Err(Errno::WOULDBLOCK) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Admission::Full)
}

/// Host-local retained-cache allowance for one managed clustered block reader.
/// Keep it alive until the attachment has discarded its retained frames.
pub struct PeerReadReservation {
    state: Admission,
    _dataset: Option<File>,
    waiting: Option<PeerReadWait>,
}

struct PeerReadWait {
    policy: File,
    slots: Vec<File>,
    key: File,
    offset: libc::off_t,
}

impl PeerReadReservation {
    pub const RESIDENT_BYTES: usize = PEER_BYTES as usize;

    /// Reserve a small part of a host slot and the exact dataset's allowance.
    #[must_use]
    pub fn on_host(pool: [u8; 16], dataset: [u8; 16], wait_on_dataset: bool) -> Self {
        match Self::admit(Path::new(RUNTIME_ANCHOR), pool, dataset, wait_on_dataset) {
            Ok(admitted) => admitted,
            Err(error) => {
                eprintln!("peer read cache: /run/tidefs/cache-ram: {error}; retention disabled");
                Self::without_slot(Admission::Full)
            }
        }
    }

    #[must_use]
    pub fn status(&self) -> &'static str {
        match self.state {
            Admission::Reserved(_) => "reserved",
            Admission::Full => "bypassed",
            Admission::Unconfigured => "not_configured",
        }
    }

    #[must_use]
    pub fn permits_retention(&self) -> bool {
        !matches!(self.state, Admission::Full)
    }

    #[must_use]
    pub fn waiting_on_dataset(&self) -> bool {
        self.waiting.is_some()
    }

    fn without_slot(state: Admission) -> Self {
        Self { state, _dataset: None, waiting: None }
    }

    #[cfg(test)]
    fn open(anchor: &Path, pool: [u8; 16], dataset: [u8; 16]) -> io::Result<Self> {
        Self::admit(anchor, pool, dataset, false)
    }

    fn admit(anchor: &Path, pool: [u8; 16], dataset: [u8; 16], wait_on_dataset: bool) -> io::Result<Self> {
        let Some((policy, slots)) = policy_and_slots(anchor, OFlags::RDWR)? else {
            return Ok(Self::without_slot(Admission::Unconfigured));
        };
        let Some(first_slot) = slots.first() else {
            return Ok(Self::without_slot(Admission::Full));
        };
        // Anchor dataset claims on slot zero, not the replaceable count file.
        // Use a separate open description so this range lock does not keep a
        // shared flock on slot zero when the payload cell is in another slot.
        let key = same_mount(&policy, "slot-0", OFlags::RDWR)?;
        let key_meta = trusted(&key, true)?;
        let slot_meta = first_slot.metadata()?;
        if key_meta.nlink() != 1 || (key_meta.dev(), key_meta.ino()) != (slot_meta.dev(), slot_meta.ino()) {
            return Err(io::Error::other("cache RAM dataset lock differs from slot zero"));
        }
        // A collision may conservatively deny retention; it cannot grant
        // two claims for one exact (Pool, dataset).
        let mut hash = blake3::Hasher::new_derive_key("tidefs:node-peer-cache-dataset:v1");
        hash.update(&pool);
        hash.update(&dataset);
        let offset = (u32::from_le_bytes(hash.finalize().as_bytes()[..4].try_into().unwrap()) >> 1)
            as libc::off_t;
        if !try_cell(&key, PEER_CELLS + offset)? {
            let mut denied = Self::without_slot(Admission::Full);
            if wait_on_dataset {
                denied.waiting = Some(PeerReadWait { policy, slots, key, offset });
            }
            return Ok(denied);
        }
        Self::claim_cell(policy, slots, key, offset)
    }

    /// Retry an outstanding dataset conflict; never admit through a replacement
    /// policy. A waiter holds no cell. An absent, broken or full policy does
    /// not queue another retry once the dataset lock becomes available.
    #[must_use]
    pub fn retry_on_host(&mut self) -> bool {
        self.retry(Path::new(RUNTIME_ANCHOR)).unwrap_or(false)
    }

    fn retry(&mut self, anchor: &Path) -> io::Result<bool> {
        let Some(wait) = self.waiting.take() else { return Ok(false) };
        if !try_cell(&wait.key, PEER_CELLS + wait.offset)? {
            self.waiting = Some(wait);
            return Ok(false);
        }
        let Some((policy, slots)) = policy_and_slots(anchor, OFlags::RDWR)? else { return Ok(false) };
        if !same_inode(&policy, &wait.policy)? || slots.len() != wait.slots.len() {
            return Ok(false);
        }
        for (now, before) in slots.iter().zip(&wait.slots) {
            if !same_inode(now, before)? {
                return Ok(false);
            }
        }
        *self = Self::claim_cell(policy, slots, wait.key, wait.offset)?;
        Ok(matches!(self.state, Admission::Reserved(_)))
    }

    fn claim_cell(policy: File, slots: Vec<File>, key: File, offset: libc::off_t) -> io::Result<Self> {
        for slot in slots {
            // Whole Pools use an exclusive flock. Peer readers share that
            // outer lock and reserve disjoint bytes with OFD range locks.
            match flock(&slot, FlockOperation::NonBlockingLockShared) {
                Ok(()) => (),
                Err(Errno::WOULDBLOCK) => continue,
                Err(error) => return Err(error.into()),
            }
            // Spread competing datasets across the cells of this slot.
            // Preserve slot order for whole-Pool users and visit every
            // cell once before moving on. Only a kernel lock grants space.
            let first = offset % PEER_CELLS;
            for cell in (first..PEER_CELLS).chain(0..first) {
                if try_cell(&slot, cell)? {
                    return Ok(Self {
                        state: Admission::Reserved(Reservation { _slot: slot, _policy: policy }),
                        _dataset: Some(key),
                        waiting: None,
                    });
                }
            }
        }
        Ok(Self::without_slot(Admission::Full))
    }
}

fn same_inode(a: &File, b: &File) -> io::Result<bool> {
    let (a, b) = (a.metadata()?, b.metadata()?);
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

fn try_cell(file: &File, offset: libc::off_t) -> io::Result<bool> {
    let range = libc::flock {
        l_type: libc::F_WRLCK as _,
        l_whence: libc::SEEK_SET as _,
        l_start: offset,
        l_len: 1,
        l_pid: 0,
    };
    match fcntl(file.as_raw_fd(), FcntlArg::F_OFD_SETLK(&range)) {
        Ok(_) => Ok(true),
        Err(nix::errno::Errno::EAGAIN | nix::errno::Errno::EACCES) => Ok(false),
        Err(error) => Err(io::Error::from_raw_os_error(error as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires root ownership of a disposable cache policy"]
    fn waiting_peer_rechecks_the_roster_and_takes_both_locks() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path();
        let dir = path.join("tidefs/cache-ram");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("limit"), b"1\n").unwrap();
        let slot = dir.join("slot-0");
        File::create(&slot).unwrap();
        let open = || PeerReadReservation::admit(path, [1; 16], [2; 16], true).unwrap();
        let owner = open();
        assert_eq!(owner.status(), "reserved");
        let mut next = open();
        let mut other = open();
        assert!(next.waiting_on_dataset() && other.waiting_on_dataset());
        assert!(!next.retry(path).unwrap());
        let next_limit = dir.join("next-limit");
        std::fs::write(&next_limit, b"1\n").unwrap();
        std::fs::rename(next_limit, dir.join("limit")).unwrap();
        drop(owner);
        assert!(next.retry(path).unwrap());
        assert_eq!(next.status(), "reserved");
        assert!(!other.retry(path).unwrap());
        drop(next);
        let replacement = dir.join("replacement");
        File::create(&replacement).unwrap();
        std::fs::rename(replacement, slot).unwrap();
        assert!(!other.retry(path).unwrap());
        assert!(!other.waiting_on_dataset());
        assert!(matches!(reserve(path).unwrap(), Admission::Reserved(_)));
    }

    #[test]
    #[ignore = "requires root ownership of a disposable cache policy"]
    fn peer_cells_with_occupied_prefix() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("tidefs/cache-ram");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("limit"), b"1\n").unwrap();
        let fixture = File::create(dir.join("slot-0")).unwrap();
        flock(&fixture, FlockOperation::NonBlockingLockShared).unwrap();
        let range = libc::flock {
            l_type: libc::F_WRLCK as _,
            l_whence: libc::SEEK_SET as _,
            l_start: 0,
            l_len: PEER_CELLS / 2,
            l_pid: 0,
        };
        fcntl(fixture.as_raw_fd(), FcntlArg::F_OFD_SETLK(&range)).unwrap();
        for id in 0..32 {
            let reader = PeerReadReservation::open(parent.path(), [1; 16], [id; 16]).unwrap();
            assert_eq!(reader.status(), "reserved");
        }
        drop(fixture);
        assert!(matches!(reserve(parent.path()).unwrap(), Admission::Reserved(_)));
    }

    #[test]
    #[ignore = "requires root ownership of a disposable cache policy"]
    fn whole_pool_and_peer_cells_share_one_host_slot() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("tidefs/cache-ram");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("limit"), b"1\n").unwrap();
        File::create(dir.join("slot-0")).unwrap();
        let open_peer = |id: u16| {
            let mut dataset = [0; 16];
            dataset[..2].copy_from_slice(&id.to_le_bytes());
            PeerReadReservation::open(parent.path(), [1; 16], dataset).unwrap()
        };

        let whole = reserve(parent.path()).unwrap();
        assert!(matches!(whole, Admission::Reserved(_)));
        assert!(!open_peer(0).permits_retention());
        drop(whole);

        let first = open_peer(0);
        assert_eq!(first.status(), "reserved");
        assert!(!open_peer(0).permits_retention());
        assert!(matches!(reserve(parent.path()).unwrap(), Admission::Full));
        let count = (crate::MOUNTED_READ_RAM_BYTES / PEER_BYTES) as u16;
        let peers: Vec<_> = (1..count).map(open_peer).collect();
        assert!(peers.iter().all(PeerReadReservation::permits_retention));
        assert!(!open_peer(count).permits_retention());

        drop(first);
        assert_eq!(open_peer(0).status(), "reserved");
        assert!(matches!(reserve(parent.path()).unwrap(), Admission::Full));
        drop(peers);
        assert!(matches!(reserve(parent.path()).unwrap(), Admission::Reserved(_)));
    }

    #[test]
    #[ignore = "requires root ownership of a disposable cache policy"]
    fn dataset_lock_does_not_hold_a_whole_slot_in_flock() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("tidefs/cache-ram");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("limit"), b"2\n").unwrap();
        File::create(dir.join("slot-0")).unwrap();
        File::create(dir.join("slot-1")).unwrap();
        let open_peer = || PeerReadReservation::open(parent.path(), [1; 16], [2; 16]).unwrap();
        let whole = reserve(parent.path()).unwrap();
        assert!(matches!(whole, Admission::Reserved(_)));
        let peer = open_peer();
        assert_eq!(peer.status(), "reserved");
        assert!(matches!(reserve(parent.path()).unwrap(), Admission::Full));

        drop(whole);
        let whole = reserve(parent.path()).unwrap();
        assert!(matches!(whole, Admission::Reserved(_)));
        assert!(matches!(reserve(parent.path()).unwrap(), Admission::Full));
        assert_eq!(open_peer().status(), "bypassed");
        drop(peer);
        assert_eq!(open_peer().status(), "reserved");
    }
}
