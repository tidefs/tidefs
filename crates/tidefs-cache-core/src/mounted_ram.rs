// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use nix::fcntl::{fcntl, FcntlArg};
use nix::libc;
use rustix::fs::{
    fchmod, fchown, flistxattr, flock, mkdirat, open, openat2, renameat, renameat_with, statat, unlinkat, AtFlags,
    FlockOperation, Mode, OFlags, RenameFlags, ResolveFlags,
};
use rustix::process::{geteuid, Gid};
use rustix::io::Errno;

pub(super) enum Admission {
    Unconfigured(File),
    Disabled,
    Full,
    Reserved(Reservation),
}

/// The slot and shared policy lock live until the last cache reference dies.
pub(super) struct Reservation {
    _slot: File,
    _policy: File,
}

const FLAGS: OFlags = OFlags::NOFOLLOW.union(OFlags::NONBLOCK).union(OFlags::CLOEXEC);
const MAX_SLOTS: u8 = 32;
const DIR: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY);
const POLICY: &str = "cache-ram";
const DIR_MODE: Mode = Mode::from_bits_truncate(0o755);
const FILE_MODE: Mode = Mode::from_bits_truncate(0o644);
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

fn open_anchor(anchor: &Path) -> io::Result<File> {
    let dir = File::from(open(anchor, FLAGS | DIR, Mode::empty())?);
    trusted(&dir, false)?;
    Ok(dir)
}

fn open_policy(anchor: &File) -> io::Result<Option<File>> {
    let runtime = match same_mount(anchor, "tidefs", DIR) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    trusted(&runtime, false)?;
    let policy = match same_mount(&runtime, POLICY, DIR) {
        Ok(dir) => dir,
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    trusted(&policy, false)?;
    Ok(Some(policy))
}

fn read_limit(policy: &File) -> io::Result<(u8, File, Metadata)> {
    let limit = same_mount(policy, "limit", OFlags::RDONLY)?;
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
        .filter(|n| *n <= MAX_SLOTS)
        .ok_or_else(|| io::Error::other("expected cache RAM reservation count in 0..=32"))?;
    Ok((count, limit, meta))
}

enum Policy {
    Absent(File),
    Configured(File, Vec<File>),
}

fn policy_and_slots(anchor: &Path, access: OFlags) -> io::Result<Policy> {
    let anchor = open_anchor(anchor)?;
    // Take the guard before checking absence. A configured carrier hands off
    // to the policy lock, while an unconfigured cache keeps the anchor itself.
    flock(&anchor, FlockOperation::NonBlockingLockShared)?;
    let Some(policy) = open_policy(&anchor)? else { return Ok(Policy::Absent(anchor)) };
    flock(&policy, FlockOperation::NonBlockingLockShared)?;
    let (count, _, _) = read_limit(&policy)?;
    let slots = validate_slots(&policy, count, access)?;
    Ok(Policy::Configured(policy, slots))
}

fn validate_slots(policy: &File, count: u8, access: OFlags) -> io::Result<Vec<File>> {
    // Validate the entire roster even when the first slot is free.
    let mut slots = Vec::with_capacity(usize::from(count));
    for i in 0..count {
        let slot = same_mount(policy, &format!("slot-{i}"), access)?;
        if trusted(&slot, true)?.nlink() != 1 {
            return Err(io::Error::other("cache RAM slot must have exactly one name"));
        }
        slots.push(slot);
    }
    Ok(slots)
}

/// Publish a new, complete Linux host RAM policy without touching an existing one.
/// Refuses while an unconfigured cache holds the shared runtime anchor. Stop
/// older attachments before initial setup: those may not hold that guard.
pub fn initialize_mounted_ram_slots(count: u8) -> io::Result<()> {
    if !geteuid().is_root() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "host RAM policy updates require root"));
    }
    initialize_slots(Path::new(RUNTIME_ANCHOR), count)
}

fn initialize_slots(anchor: &Path, count: u8) -> io::Result<()> {
    validate_count(count)?;
    let anchor = open_anchor(anchor)?;
    match flock(&anchor, FlockOperation::NonBlockingLockExclusive) {
        Err(Errno::WOULDBLOCK) => return Err(io::Error::new(io::ErrorKind::WouldBlock,
            "host RAM policy initialization is held by an unconfigured cache or another initializer")),
        result => result?,
    }
    let created = match mkdirat(&anchor, "tidefs", DIR_MODE) {
        Ok(()) => true,
        Err(Errno::EXIST) => false,
        Err(error) => return Err(error.into()),
    };
    let runtime = same_mount(&anchor, "tidefs", DIR)?;
    trusted(&runtime, false)?;
    if created {
        fchmod(&runtime, DIR_MODE)?;
    }
    match statat(&runtime, POLICY, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => return Err(existing_policy()),
        Err(Errno::NOENT) => (),
        Err(error) => return Err(error.into()),
    }
    anchor.sync_all()?;

    // Construct the roster off-name. Never recycle a previous stage: it may
    // belong to another initializer or to a process that stopped mid-write.
    let stage = (0..MAX_SLOTS).find_map(|i| {
        let name = format!(".cache-ram-{}-{i}", std::process::id());
        match mkdirat(&runtime, name.as_str(), Mode::RWXU) {
            Ok(()) => Some(Ok(name)),
            Err(Errno::EXIST) => None,
            Err(error) => Some(Err(error)),
        }
    }).ok_or_else(|| io::Error::other("no free host RAM policy staging name"))??;

    let populate_and_publish = |dir: &File| -> io::Result<()> {
        let limit = create_policy_file(dir, "limit")?;
        writeln!(&limit, "{count}")?;
        require_plain_limit(&limit)?;
        limit.sync_all()?;
        for i in 0..MAX_SLOTS {
            create_policy_file(dir, &format!("slot-{i}"))?.sync_all()?;
        }
        fchmod(dir, DIR_MODE)?;
        dir.sync_all()?;
        renameat_with(&runtime, stage.as_str(), &runtime, POLICY, RenameFlags::NOREPLACE)
            .map_err(|error| if error == Errno::EXIST {
                existing_policy()
            } else {
                error.into()
            })
    };
    let result = match same_mount(&runtime, stage.as_str(), DIR) {
        Ok(dir) => populate_and_publish(&dir).inspect_err(|_| {
            let _ = unlinkat(&dir, "limit", AtFlags::empty());
            for i in 0..MAX_SLOTS {
                let _ = unlinkat(&dir, format!("slot-{i}").as_str(), AtFlags::empty());
            }
        }),
        Err(error) => Err(error.into()),
    };
    if result.is_err() {
        let _ = unlinkat(&runtime, stage.as_str(), AtFlags::REMOVEDIR);
    }
    result?;
    runtime.sync_all().map_err(|error| io::Error::new(error.kind(),
        format!("host RAM policy published but cannot sync its parent: {error}")))
}

fn existing_policy() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "a host RAM policy already exists")
}

fn create_policy_file(dir: &File, name: &str) -> io::Result<File> {
    let file = File::from(openat2(
        dir, name, FLAGS | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        Mode::RUSR | Mode::WUSR, ResolveFlags::NO_XDEV,
    )?);
    fchmod(&file, FILE_MODE)?;
    Ok(file)
}

fn validate_count(count: u8) -> io::Result<()> {
    if count > MAX_SLOTS {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected cache RAM reservation count in 0..=32"));
    }
    Ok(())
}

/// Change the count in an existing host RAM policy without replacing its slots.
/// The write is refused while any participating carrier holds the policy lock.
/// This does not create, remove, or live-resize an existing cache.
pub fn set_mounted_ram_slots(count: u8) -> io::Result<u8> {
    if !geteuid().is_root() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "host RAM policy updates require root"));
    }
    update_slots(Path::new(RUNTIME_ANCHOR), count)
}

fn update_slots(anchor: &Path, count: u8) -> io::Result<u8> {
    validate_count(count)?;
    let policy = open_policy(&open_anchor(anchor)?)?.ok_or_else(|| io::Error::new(
        io::ErrorKind::NotFound, "no configured host RAM policy"))?;
    match flock(&policy, FlockOperation::NonBlockingLockExclusive) {
        Err(Errno::WOULDBLOCK) => return Err(io::Error::new(
            io::ErrorKind::WouldBlock, "host RAM policy is held by a carrier or another update")),
        result => result?,
    }
    let (old, limit, meta) = read_limit(&policy)?;
    validate_slots(&policy, old.max(count), OFlags::RDONLY)?;
    if old == count {
        return Ok(old);
    }
    require_plain_limit(&limit)?;

    // Readers cannot see a partial count. An interrupted writer may leave
    // the private temporary name; it is never used for admission.
    let temp = format!(".limit-{}", std::process::id());
    match unlinkat(&policy, temp.as_str(), AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => (),
        Err(error) => return Err(error.into()),
    }
    let mut next = File::from(openat2(
        &policy, temp.as_str(), FLAGS | OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
        Mode::RUSR | Mode::WUSR, ResolveFlags::NO_XDEV,
    )?);
    let result = (|| -> io::Result<()> {
        writeln!(next, "{count}")?;
        if next.metadata()?.gid() != meta.gid() {
            fchown(&next, None, Some(Gid::from_raw(meta.gid())))?;
        }
        fchmod(&next, Mode::from_bits_truncate(meta.mode() & 0o777))?;
        require_plain_limit(&next)?;
        next.sync_all()?;
        renameat(&policy, temp.as_str(), &policy, "limit")?;
        policy.sync_all().map_err(|error| io::Error::new(error.kind(),
            format!("host RAM count published but cannot sync policy directory: {error}")))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = unlinkat(&policy, temp.as_str(), AtFlags::empty());
    }
    result.map(|()| old)
}

// Do not silently drop a custom ACL or inherit policy-directory metadata
// that changes the replacement's accessibility.
fn require_plain_limit(file: &File) -> io::Result<()> {
    match flistxattr(file, &mut [] as &mut [u8]) {
        Ok(0) | Err(Errno::NOTSUP) => Ok(()),
        Ok(_) => Err(io::Error::other("cache RAM limit has extended attributes; count not changed")),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn reserve(anchor: &Path) -> io::Result<Admission> {
    let (policy, slots) = match policy_and_slots(anchor, OFlags::RDONLY)? {
        Policy::Absent(anchor) => return Ok(Admission::Unconfigured(anchor)),
        Policy::Configured(policy, slots) => (policy, slots),
    };
    if slots.is_empty() {
        return Ok(Admission::Disabled);
    }
    for slot in slots {
        match flock(&slot, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Admission::Reserved(Reservation { _slot: slot, _policy: policy })),
            Err(Errno::WOULDBLOCK) => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Admission::Full)
}

/// Host-local retained-cache allowance for one small cache of a dataset.
/// Keep it alive until the attachment has discarded its retained state.
pub struct PeerReadReservation {
    state: Admission,
    _dataset: Option<File>,
}

impl PeerReadReservation {
    pub const RESIDENT_BYTES: usize = PEER_BYTES as usize;

    /// Reserve a small part of a host slot and the exact dataset's allowance.
    #[must_use]
    pub fn on_host(pool: [u8; 16], dataset: [u8; 16]) -> Self {
        match Self::open(Path::new(RUNTIME_ANCHOR), pool, dataset) {
            Ok(admitted) => admitted,
            Err(error) => {
                tidefs_diagnostic_output::message(format_args!(
                    "peer read cache: /run/tidefs/cache-ram: {error}; retention disabled"
                ));
                Self::without_slot(Admission::Full)
            }
        }
    }

    #[must_use]
    pub fn status(&self) -> &'static str {
        match self.state {
            Admission::Reserved(_) => "reserved",
            Admission::Disabled | Admission::Full => "bypassed",
            Admission::Unconfigured(_) => "not_configured",
        }
    }

    pub(super) fn is_reserved(&self) -> bool {
        matches!(self.state, Admission::Reserved(_))
    }

    #[must_use]
    pub fn permits_retention(&self) -> bool {
        !matches!(self.state, Admission::Disabled | Admission::Full)
    }

    fn without_slot(state: Admission) -> Self {
        Self { state, _dataset: None }
    }

    fn open(anchor: &Path, pool: [u8; 16], dataset: [u8; 16]) -> io::Result<Self> {
        let (policy, slots) = match policy_and_slots(anchor, OFlags::RDWR)? {
            Policy::Absent(anchor) => return Ok(Self::without_slot(Admission::Unconfigured(anchor))),
            Policy::Configured(policy, slots) => (policy, slots),
        };
        let Some(first_slot) = slots.first() else {
            return Ok(Self::without_slot(Admission::Disabled));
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
            return Ok(Self::without_slot(Admission::Full));
        }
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
                    });
                }
            }
        }
        Ok(Self::without_slot(Admission::Full))
    }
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
    fn initial_policy_waits_for_both_unconfigured_cache_roles() {
        let parent = tempfile::tempdir().unwrap();
        let anchor = parent.path();
        let whole = reserve(anchor).unwrap();
        assert!(matches!(whole, Admission::Unconfigured(_)));
        let peer = PeerReadReservation::open(anchor, [1; 16], [2; 16]).unwrap();
        assert_eq!(peer.status(), "not_configured");
        let rejected = || {
            assert_eq!(initialize_slots(anchor, 1).unwrap_err().kind(), io::ErrorKind::WouldBlock);
            assert!(!anchor.join("tidefs/cache-ram").exists());
        };
        rejected();
        drop(whole);
        rejected();
        drop(peer);
        initialize_slots(anchor, 1).unwrap();
        assert!(matches!(reserve(anchor).unwrap(), Admission::Reserved(_)));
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
