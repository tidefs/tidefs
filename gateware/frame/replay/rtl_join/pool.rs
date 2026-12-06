// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::sync::{Arc, Mutex};
use tidefs_local_member::{
    AttachedVolume, FileJoinPort, FramePlacement, JoinEdge, LocalPool, PoolTree, RootStamp,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    ReservedAtCompletion,
    RegressedCreditHigh,
    DroppedCreditCommit,
    LostCreditRead,
    LostProducerRead,
    DamagedBeat,
}

struct PoolPort {
    failure: Failure,
    rtl: Rtl,
    loss: Arc<Mutex<Fault>>,
}
#[derive(Default)]
struct Fault {
    armed: bool,
    target: Option<PoolTree>, // None selects the allocator for the takeover tests.
    matched: bool,
    unwind_after_credit: bool,
    injected: bool,
    starts: u64,
    owner: Option<NonZeroU64>,
}
impl PoolPort {
    fn new(
        sim: &std::ffi::OsStr,
        failure: Failure,
        armed: bool,
    ) -> io::Result<(Box<Self>, Arc<Mutex<Fault>>)> {
        let loss = Arc::new(Mutex::new(Fault {
            armed,
            ..Fault::default()
        }));
        Ok((
            Box::new(Self {
                failure,
                rtl: Rtl::open(sim.to_owned())?,
                loss: loss.clone(),
            }),
            loss,
        ))
    }
    fn sample(&self, e: Edge) -> JoinEdge {
        JoinEdge {
            before: e.before,
            sampled: e.sampled,
            after: self.rtl.offer,
        }
    }
}
impl FileJoinPort for PoolPort {
    fn arm(&mut self, owner: NonZeroU64) -> io::Result<()> {
        if self.rtl.arm(owner.get())? {
            self.loss.lock().unwrap().owner = Some(owner);
            Ok(())
        } else {
            Err(io::Error::other("slot did not arm"))
        }
    }
    fn write_word(&mut self, owner: NonZeroU64, address: u16, data: u32) -> io::Result<()> {
        if self.failure == Failure::DroppedCreditCommit && address == 0x0dc {
            let mut probe = self.loss.lock().unwrap();
            if probe.armed && probe.matched {
                // The transport accepts the posted word but never clocks it
                // into the slot. The preceding low write really took place.
                probe.injected = true;
                return Ok(());
            }
        }
        if !self.rtl.register_word(owner.get(), address, 15, data)? {
            return Err(io::Error::other("register write refused"));
        }
        if address == 0x0dc {
            let mut probe = self.loss.lock().unwrap();
            if probe.matched && std::mem::take(&mut probe.unwind_after_credit) {
                // The high word really committed. Unwind outside the probe lock
                // and without invoking a process-global panic hook in this replay.
                drop(probe);
                std::panic::resume_unwind(Box::new(InterruptedCredit));
            }
        }
        Ok(())
    }
    fn read_word(&mut self, owner: NonZeroU64, address: u16) -> io::Result<u32> {
        let word = self.rtl.read_word(owner, address)?;
        let mut fault = self.loss.lock().unwrap();
        if self.failure == Failure::RegressedCreditHigh
            && address == 0x0dc
            && fault.armed
            && fault.matched
            && !fault.injected
        {
            // Corrupt only the first high response. A blind retry would see a
            // perfectly good second triple after the impossible regression.
            fault.injected = true;
            return Ok(word.checked_add(1).unwrap());
        }
        if fault.armed
            && fault.matched
            && matches!(
                (self.failure, address),
                (Failure::LostProducerRead, 0x0d0) | (Failure::LostCreditRead, 0x0d8)
            )
        {
            fault.injected = true;
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(word)
    }
    fn start(&mut self, head: &JoinRegistration) -> io::Result<JoinEdge> {
        // Select the faulted leaf by its canonical object identity, not by
        // an assumed number or order of participant calls.
        {
            let mut probe = self.loss.lock().unwrap();
            probe.starts += 1;
            probe.matched = head.expected[40..56]
                == probe
                    .target
                    .unwrap_or(PoolTree::Allocator)
                    .key(head.dataset.0, NonZeroU64::MIN)
                    .object
                    .0;
        }
        let e = self.rtl.descriptor(head.record(), head, true, &[0; 216])?;
        Ok(self.sample(e))
    }
    fn receipt(&mut self, rx: ReceiptOffer) -> io::Result<(JoinEdge, bool)> {
        let e = self
            .rtl
            .control_receipt(None, Some((rx, true)), false, &[0; 216])?;
        let taken = e.receipt_taken;
        Ok((self.sample(e), taken))
    }
    fn run(
        &mut self,
        read: &mut dyn FnMut(u128, u64) -> Result<[u8; 32], Error>,
    ) -> Result<(), Error> {
        for _ in 0..2048 {
            if self.rtl.completion.is_some() {
                return Ok(());
            }
            if let Some(request) = self.rtl.request {
                let issue = self.rtl.memory(true, None, &[0; 216])?;
                if issue.read != Some(request) {
                    return Err(Error::InvalidJoinTransfer);
                }
                let mut data = read(request.tag, request.address)?;
                if self.failure == Failure::DamagedBeat
                    && request.address % FRAME_BYTES as u64 == 64
                {
                    let mut fault = self.loss.lock().unwrap();
                    if fault.armed && fault.matched && !fault.injected {
                        data[0] ^= 1;
                        fault.injected = true;
                    }
                }
                self.rtl
                    .memory(false, Some((request, 32, data)), &[0; 216])?;
            } else {
                self.rtl.tick(&[0; 216])?;
            }
        }
        Err(io::Error::from(io::ErrorKind::TimedOut).into())
    }
    fn take(&mut self, id: NonZeroU64, pos: u64) -> io::Result<(JoinEdge, CompletionRecord)> {
        let upset = {
            let mut probe = self.loss.lock().unwrap();
            let upset = self.failure == Failure::ReservedAtCompletion
                && probe.armed
                && probe.matched
                && !probe.injected;
            probe.injected |= upset;
            upset
        };
        if upset {
            let held = self.rtl.completion.expect("allocator result not held");
            assert_eq!(held[24..28], (JoinStatus::StableLocal as u32).to_le_bytes());
            self.rtl.edge(b"X".to_vec())?;
        }
        let e = self.rtl.ready(id.get(), pos, &[0; 216])?;
        if upset {
            assert!(
                e.completion.is_none(),
                "reserved slot delivered allocator result"
            );
            assert_eq!(e.sampled[32] & 1, 0, "reserved slot took allocator result");
        }
        let record = e
            .completion
            .ok_or_else(|| io::Error::other("missing held record"))?;
        Ok((self.sample(e), record))
    }
}

struct InterruptedCredit;

fn unwind_after_credit(
    sim: &std::ffi::OsStr,
    id: MemberIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let vol = DatasetId([33; 16]);
    let mut pool =
        LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 32 * FRAME_BYTES as u64)?;
    pool.create_volume(vol, 8192)?;
    drop(pool);
    let (port, probe) = PoolPort::new(sim, Failure::LostProducerRead, false)?;
    let mut disk = AttachedVolume::open_with_file_port(&path, id, vol, 0, port)?;
    let committed = disk.write(0, b"before")?;
    assert_eq!(disk.flush()?, committed);
    probe.lock().unwrap().unwind_after_credit = true;
    let interrupted =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| disk.write(0, b"orphan")));
    assert!(
        matches!(interrupted, Err(p) if p.is::<InterruptedCredit>()),
        "allocator credit callback did not unwind"
    );
    assert!(
        matches!(disk.read(0, 6), Err(Error::WriterFenced)),
        "caught callback unwind left the volume reader live"
    );
    let starts = probe.lock().unwrap().starts;
    assert!(matches!(disk.write(0, b"retry!"), Err(Error::WriterFenced)));
    assert!(matches!(disk.flush(), Err(Error::WriterFenced)));
    assert_eq!(probe.lock().unwrap().starts, starts);
    drop(disk);
    let reader = MemberReader::open(&path, id)?;
    let view = reader.recover_pool(0)?;
    assert_eq!(view.stamp(), committed);
    assert_eq!(view.read_volume(vol, 0, 6)?, b"before");
    assert_eq!(
        view.inspect_append_recovery()?.abandoned_prefix_bytes,
        4 * FRAME_BYTES as u64
    );
    println!("Caught unwind after allocator credit fenced the volume; reopen retained its acknowledged bytes");
    Ok(())
}

#[path = "block.rs"]
mod block;

#[path = "guest.rs"]
mod guest;

#[path = "namespace.rs"]
mod namespace;

pub(super) fn recovery(
    sim: std::ffi::OsString,
    id: MemberIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    unwind_after_credit(&sim, id)?;
    for failure in [
        Failure::ReservedAtCompletion,
        Failure::RegressedCreditHigh,
        Failure::DroppedCreditCommit,
        Failure::LostCreditRead,
        Failure::LostProducerRead,
        Failure::DamagedBeat,
    ] {
        try_recovery(sim.clone(), id, failure)?;
    }
    namespace::rename_recovery(&sim, id)?;
    guest::write_recovery(&sim, id)?;
    block::write_recovery(&sim, id)?;
    Ok(())
}
fn try_recovery(
    sim: std::ffi::OsString,
    id: MemberIdentity,
    failure: Failure,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pool");
    let (port, fault) = PoolPort::new(&sim, failure, false)?;
    let size = 2 * LABEL_AREA_BYTES + 32 * FRAME_BYTES as u64;
    let mut pool = LocalPool::create_new_with_file_port(&path, id, size, port)?;
    let vol = DatasetId([4; 16]);
    pool.create_volume(vol, 8192)?;
    let prior = pool.write_volume(vol, 0, b"before")?;
    assert_eq!(pool.view()?.read_volume(vol, 0, 6)?, b"before");
    let abandoned_offset = size - LABEL_AREA_BYTES - pool.view()?.remaining_append_bytes();
    fault.lock().unwrap().armed = true;
    let result = pool.write_volume(vol, 0, b"orphan");
    match failure {
        Failure::ReservedAtCompletion => assert!(
            matches!(result, Err(Error::Io(e)) if e.kind()==io::ErrorKind::Other && e.to_string()=="missing held record")
        ),
        Failure::RegressedCreditHigh => assert!(
            matches!(&result,Err(Error::Io(e)) if e.kind()==io::ErrorKind::InvalidData),
            "regressed credit high allowed overwrite: {result:?}"
        ),
        Failure::LostProducerRead | Failure::LostCreditRead => {
            assert!(matches!(result,Err(Error::Io(e)) if e.kind()==io::ErrorKind::TimedOut))
        }
        Failure::DroppedCreditCommit => assert!(
            matches!(result, Err(Error::InvalidJoinTransfer)),
            "unconfirmed allocator credit allowed overwrite: {result:?}"
        ),
        Failure::DamagedBeat => assert!(matches!(
            result,
            Err(Error::JoinFailed(JoinStatus::IntegrityMismatch))
        )),
    }
    assert!(
        fault.lock().unwrap().injected,
        "allocator fault was not exercised"
    );
    assert!(matches!(
        pool.write_volume(vol, 0, b"retry!"),
        Err(Error::WriterFenced)
    ));
    drop(pool);
    let reader = MemberReader::open(&path, id)?;
    let view = reader.recover_pool(0)?;
    assert_eq!(view.stamp(), prior);
    assert_eq!(view.read_volume(vol, 0, 6)?, b"before");
    // Check an authenticated new data frame directly: failure happened after
    // the file write, not before staging. Recovery still excludes this extent.
    let mut payload = vec![0; tidefs_canonical_frame::MAX_PAYLOAD];
    payload[..6].copy_from_slice(b"orphan");
    let frame = tidefs_canonical_frame::encode_into(
        FrameKey {
            dataset: vol,
            object: ObjectId(*b"TIDE:VOL:RAW:v1\0"),
            kind: Kind::Data,
            version: prior.generation.get() + 1,
            ordinal: 0,
        },
        &payload,
        &mut [0; FRAME_BYTES],
    )
    .map_err(Error::from)?;
    let orphan = FramePlacement {
        identity: id,
        offset: abandoned_offset,
        allocation_generation: NonZeroU64::MIN,
        frame,
    };
    assert_eq!(reader.read_frame(&orphan)?, payload);
    assert_eq!(
        view.inspect_append_recovery()?.abandoned_prefix_bytes,
        4 * FRAME_BYTES as u64
    );
    println!(
        "File-pool recovery retained the committed volume after {failure:?} on the allocator Join"
    );
    drop(reader);
    takeover(&path, &sim, id, vol, prior, orphan, failure)?;
    Ok(())
}

fn takeover(
    path: &std::path::Path,
    sim: &std::ffi::OsStr,
    id: MemberIdentity,
    vol: DatasetId,
    prior: RootStamp,
    orphan: FramePlacement,
    failure: Failure,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::{fs, os::unix::fs::FileExt};
    // Damage only the primary tip of this private fixture. Compare the whole
    // member, including both descriptor areas, across two kinds of refusal.
    let block = FRAME_BYTES as u64;
    let offset = (1 + prior.generation.get() % 2) * block;
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.write_all_at(&[0; FRAME_BYTES], offset)?;
    file.sync_all()?;
    drop(file);
    let before = fs::read(path)?;
    let (port, probe) = PoolPort::new(sim, failure, false)?;
    assert!(matches!(
        AttachedVolume::open_with_file_port(path, id, DatasetId([99; 16]), 0, port),
        Err(Error::VolumeNotFound)
    ));
    assert!(
        probe.lock().unwrap().owner.is_none(),
        "port armed before volume selection"
    );
    assert!(fs::read(path)? == before, "volume refusal modified member");
    let (mut busy, _) = PoolPort::new(sim, failure, false)?;
    assert!(busy.rtl.arm(u64::MAX)?);
    assert!(matches!(
        LocalPool::import_with_file_port(path, id, prior.generation.get(), busy),
        Err(Error::Io(_))
    ));
    assert!(
        fs::read(path)? == before,
        "port refusal repaired or published a descriptor"
    );

    // Fail the replacement allocator after it reached disk. Repairing the
    // surviving tip is allowed now, but no successor may become authoritative.
    let (port, rejected) = PoolPort::new(sim, failure, true)?;
    let denied = LocalPool::import_with_file_port(path, id, prior.generation.get(), port);
    match failure {
        Failure::ReservedAtCompletion => assert!(
            matches!(denied, Err(Error::Io(e)) if e.kind()==io::ErrorKind::Other && e.to_string()=="missing held record")
        ),
        Failure::RegressedCreditHigh => {
            assert!(matches!(denied,Err(Error::Io(e)) if e.kind()==io::ErrorKind::InvalidData))
        }
        Failure::LostProducerRead | Failure::LostCreditRead => {
            assert!(matches!(denied,Err(Error::Io(e)) if e.kind()==io::ErrorKind::TimedOut))
        }
        Failure::DroppedCreditCommit => assert!(matches!(denied, Err(Error::InvalidJoinTransfer))),
        Failure::DamagedBeat => assert!(matches!(
            denied,
            Err(Error::JoinFailed(JoinStatus::IntegrityMismatch))
        )),
    }
    assert!(rejected.lock().unwrap().injected);
    let reader = MemberReader::open(path, id)?;
    let view = reader.recover_pool(0)?;
    assert_eq!(view.stamp(), prior);
    assert_eq!(view.read_volume(vol, 0, 6)?, b"before");
    let skipped = view.inspect_append_recovery()?.abandoned_prefix_bytes;
    assert_eq!(
        skipped,
        5 * block,
        "failed takeover allocator must also be abandoned"
    );
    let next = orphan.offset + skipped;
    drop(reader);

    let (port, accepted) = PoolPort::new(sim, failure, false)?;
    let pool = LocalPool::import_with_file_port(path, id, prior.generation.get(), port)?;
    let stamp = pool.view()?.stamp();
    assert_eq!(stamp.generation, prior.generation.checked_add(1).unwrap());
    assert_eq!(
        accepted.lock().unwrap().starts,
        1,
        "dirty takeover must join its changed allocator"
    );
    assert_ne!(
        accepted.lock().unwrap().owner,
        rejected.lock().unwrap().owner
    );
    drop(pool);
    let reader = MemberReader::open(path, id)?;
    assert_eq!(
        reader
            .recover_root(stamp.generation.get())?
            .roots
            .allocator
            .offset,
        next
    );
    assert_eq!(
        reader
            .recover_pool(0)?
            .inspect_append_recovery()?
            .abandoned_prefix_bytes,
        0
    );
    drop(reader);

    // On a clean takeover, the existing allocator is reused. The port still
    // owns future writes; it is not merely an initialization hook.
    let (port, attached) = PoolPort::new(sim, failure, false)?;
    let mut disk =
        AttachedVolume::open_with_file_port(path, id, vol, stamp.generation.get(), port)?;
    assert!(attached.lock().unwrap().owner.is_some());
    assert_eq!(attached.lock().unwrap().starts, 0);
    assert_eq!(
        disk.flush()?.generation,
        stamp.generation.checked_add(1).unwrap()
    );
    assert_eq!(disk.read(0, 6)?, b"before");
    let written = disk.write(0, b"after!")?;
    assert_eq!(disk.flush()?, written);
    assert!(attached.lock().unwrap().starts > 0);
    drop(disk);
    let reader = MemberReader::open(path, id)?;
    let view = reader.recover_pool(0)?;
    assert_eq!(view.stamp(), written);
    assert_eq!(view.read_volume(vol, 0, 6)?, b"after!");
    assert_eq!(
        &reader.read_frame(&orphan)?[..6],
        b"orphan",
        "takeover overwrote an abandoned extent"
    );
    println!("Clocked volume takeover skipped the failed {failure:?} allocator and reopened a later write");
    Ok(())
}
