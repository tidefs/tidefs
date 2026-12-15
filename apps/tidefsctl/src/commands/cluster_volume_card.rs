// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::filesystem_card::{receive_card, recalled, unused_refusal, Selection};
use super::filesystem_guest::serve_with_recall;
use super::quorum::block_deployment::BlockOwnerArgs;
use crate::commands::quorum_holder::{acquire, bad, return_grant};
use rustix::net::{send, SendFlags};
use serde::Deserialize;
use std::io::{self, Write};
use std::os::fd::AsFd;
use tidefs_card_peer::{link::Link, Block, Volume};
use tidefs_delegation_rpc::{Access, VOLUME_BLOCK_BYTES as BLOCK};
use tidefs_guest_volume::{volume_serial, StableIo};
use tidefs_local_member::{linux_block_sectors, DatasetId};
use tidefs_pool_log::write_rpc::BlockQueue;
use tokio::runtime::Runtime;

#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(flatten)]
    owner: BlockOwnerArgs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
enum Export {
    QuorumVolume { authority: [u8; 32] },
}

struct Disk<'a> {
    queue: BlockQueue<'a>,
    rt: &'a Runtime,
    slot: u64,
    bytes: u64,
    index: u64,
}

fn block(at: u64, len: usize) -> io::Result<usize> {
    if at % BLOCK as u64 != 0 || len != BLOCK {
        return Err(bad("card quorum volume requires one aligned 4 KiB block"));
    }
    usize::try_from(at / BLOCK as u64).map_err(|_| bad("block index overflow"))
}

impl StableIo for Disk<'_> {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let n = block(at, len)?;
        let mut data = vec![0; BLOCK];
        self.slot = self.rt.block_on(self.queue.read_routed(self.slot, n, &mut data))?;
        Ok(data)
    }

    fn write_at(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        let n = block(at, bytes.len())?;
        let (slot, written) = self.rt.block_on(self.queue.write_routed(self.slot, n, bytes))?;
        self.slot = slot;
        self.index = written.index.get();
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.queue.flush().map(|_| ())
    }
}

impl Volume for Disk<'_> {
    fn read_only(&self) -> bool { false }
    fn capacity(&self) -> u64 { self.bytes }
    fn generation(&self) -> u64 { self.index }
}

pub(super) fn run(args: Args) -> io::Result<()> {
    let (wire, control) = (io::stdin(), io::stdout());
    let (mut manager, s, key): (_, Selection<Export>, _) = receive_card(wire.as_fd(), control.as_fd())?;
    let Export::QuorumVolume { authority } = s.export;
    let owner = args.owner.prepare_writer()?;
    owner.check_state_dir()?;
    let (seal, bytes) = owner.card_volume();
    if (owner.scope.pool, owner.scope.dataset, seal) != (s.pool, s.dataset, authority) {
        return Err(bad("quorum card authority does not match the selected volume"));
    }
    let sectors = linux_block_sectors(bytes).ok_or_else(|| bad("invalid quorum card capacity"))?;
    let serial = volume_serial(s.pool, DatasetId(s.dataset));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(owner.discover());
    let (client, holder) = owner.start()?;
    let (slot, offer) = rt.block_on(acquire(&client, &holder, Access::Write, 1))?;
    let opened = offer.view.applied_index.get();
    let return_grant = || rt.block_on(return_grant(&client, &holder, offer, slot));
    if opened < s.minimum_generation {
        return Err(unused_refusal(bad("regressed quorum grant"), return_grant()));
    }
    let grant = s.grant(opened, key)?;
    let queue = client.attach_block_queue(&holder, offer)
        .map_err(|error| unused_refusal(error, return_grant()))?;
    let mut disk = Disk { queue, rt: &rt, slot, bytes, index: opened };
    let mut card = Block::new(grant, serial);
    let link = Link { ethernet: wire.as_fd(), manager: manager.as_fd() };
    let mut counts = [0u64; 5];
    let mut exposed = false;
    let served = serve_with_recall(&client, &holder, slot, offer, |stop| {
        disk.flush()?;
        let mut ready = [0u8; 37];
        ready[..8].copy_from_slice(&opened.to_le_bytes());
        ready[8..16].copy_from_slice(&sectors.to_le_bytes());
        ready[16..36].copy_from_slice(&serial);
        ready[36] = 2; // Single-block quorum geometry, not a local RW grant.
        holder.publish_attachment(offer, || {
            // A partial send cannot prove the card never saw the grant.
            exposed = true;
            if send(&manager, &ready, SendFlags::DONTWAIT | SendFlags::NOSIGNAL)? != ready.len() {
                return Err(io::Error::other("short card admission report"));
            }
            Ok(())
        }).map_err(recalled)??;
        link.serve_until(Some(stop.as_fd()), |bytes| {
            if let Some(reply) = card.exchange(&mut disk, bytes)? {
                if let Some((op, _, _)) = reply.operation {
                    counts[op as usize] += 1;
                }
                holder.publish_attachment(offer, || link.send_now(reply.bytes)).map_err(recalled)??;
            }
            Ok(())
        })
    });
    if let Err(error) = served {
        if !exposed {
            return Err(unused_refusal(error, disk.queue.finish_unused().and_then(|()| return_grant())));
        }
        return Err(error);
    }
    let last = disk.index;
    // The D command already attests platform fencing. An unfinished frame
    // sequence or unsettled quorum operation must still keep the grant busy.
    disk.queue.finish_quiesced(|| {
        if card.drained() { Ok(()) } else { Err(io::Error::other("incomplete block handback")) }
    })?;
    let closed = return_grant()?;
    if closed <= last {
        return Err(io::Error::other("non-advancing quorum return"));
    }
    manager.write_all(&closed.to_le_bytes())?;
    for count in counts {
        manager.write_all(&count.to_le_bytes())?;
    }
    Ok(())
}
