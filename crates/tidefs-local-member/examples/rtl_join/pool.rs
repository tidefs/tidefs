// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::sync::{Arc, Mutex};
use tidefs_local_member::{FileJoinPort, FramePlacement, JoinEdge, LocalPool, PoolTree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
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
    allocator: bool,
    injected: bool,
}
impl PoolPort {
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
            Ok(())
        } else {
            Err(io::Error::other("slot did not arm"))
        }
    }
    fn write_word(&mut self, owner: NonZeroU64, address: u16, data: u32) -> io::Result<()> {
        if self.rtl.register_word(owner.get(), address, 15, data)? {
            Ok(())
        } else {
            Err(io::Error::other("register write refused"))
        }
    }
    fn read_word(&mut self, owner: NonZeroU64, address: u16) -> io::Result<u32> {
        let word = self.rtl.read_word(owner, address)?;
        let mut fault = self.loss.lock().unwrap();
        if self.failure == Failure::LostProducerRead
            && fault.armed
            && fault.allocator
            && address == 0x0d0
        {
            fault.injected = true;
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(word)
    }
    fn start(&mut self, head: &JoinRegistration) -> io::Result<JoinEdge> {
        // Select the allocator leaf by its canonical object identity, not by
        // an assumed number or order of participant calls.
        self.loss.lock().unwrap().allocator = head.expected[40..56]
            == PoolTree::Allocator
                .key(head.dataset.0, NonZeroU64::MIN)
                .object
                .0;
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
                    if fault.armed && fault.allocator && !fault.injected {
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
        let e = self.rtl.ready(id.get(), pos, &[0; 216])?;
        let record = e
            .completion
            .ok_or_else(|| io::Error::other("missing held record"))?;
        Ok((self.sample(e), record))
    }
}

pub(super) fn recovery(
    sim: std::ffi::OsString,
    id: MemberIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    for failure in [Failure::LostProducerRead, Failure::DamagedBeat] {
        try_recovery(sim.clone(), id, failure)?;
    }
    Ok(())
}
fn try_recovery(
    sim: std::ffi::OsString,
    id: MemberIdentity,
    failure: Failure,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pool");
    let fault = Arc::new(Mutex::new(Fault::default()));
    let port = PoolPort {
        failure,
        rtl: Rtl::open(sim)?,
        loss: fault.clone(),
    };
    let size = 2 * LABEL_AREA_BYTES + 32 * FRAME_BYTES as u64;
    let mut pool = LocalPool::create_new_with_file_port(&path, id, size, Box::new(port))?;
    let vol = DatasetId([4; 16]);
    pool.create_volume(vol, 8192)?;
    let prior = pool.write_volume(vol, 0, b"before")?;
    assert_eq!(pool.view()?.read_volume(vol, 0, 6)?, b"before");
    let abandoned_offset = size - LABEL_AREA_BYTES - pool.view()?.remaining_append_bytes();
    fault.lock().unwrap().armed = true;
    let result = pool.write_volume(vol, 0, b"orphan");
    match failure {
        Failure::LostProducerRead => {
            assert!(matches!(result,Err(Error::Io(e)) if e.kind()==io::ErrorKind::TimedOut))
        }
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
    assert_eq!(
        reader.read_frame(&FramePlacement {
            identity: id,
            offset: abandoned_offset,
            allocation_generation: NonZeroU64::MIN,
            frame
        })?,
        payload
    );
    assert_eq!(
        view.inspect_append_recovery()?.abandoned_prefix_bytes,
        4 * FRAME_BYTES as u64
    );
    println!(
        "File-pool recovery retained the committed volume after {failure:?} on the allocator Join"
    );
    Ok(())
}
