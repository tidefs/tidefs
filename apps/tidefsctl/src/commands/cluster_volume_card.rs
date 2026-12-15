// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::filesystem_card::{receive_card, recalled, unused_refusal, Selection};
use super::filesystem_guest::serve_with_recall;
use super::quorum::block_deployment::BlockOwnerArgs;
use crate::commands::quorum_holder::{acquire, bad, replay_return, return_grant};
use rustix::net::{send, SendFlags};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::num::NonZeroU64;
use std::os::fd::AsFd;
use tidefs_card_peer::{link::Link, Block, Volume};
use tidefs_delegation_rpc::{Access, Scope, VOLUME_BLOCK_BYTES as BLOCK};
use tidefs_guest_volume::{volume_serial, StableIo};
use tidefs_local_member::{linux_block_sectors, DatasetId};
use tidefs_pool_log::write_rpc::BlockQueue;
use tokio::runtime::Runtime;

#[derive(clap::Args, Debug)]
pub struct Args {
    #[command(flatten)]
    owner: BlockOwnerArgs,
    /// Replay only the recorded drain; use the supervisor's private receipt pipe.
    #[arg(long, hide = true)]
    recover_return: bool,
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

fn recover_return(args: BlockOwnerArgs) -> io::Result<()> {
    if rustix::process::geteuid().as_raw() == 0 {
        return Err(bad("card owner must be unprivileged"));
    }
    let mut request = [0; 104];
    let mut source = io::stdin().lock();
    source.read_exact(&mut request)?;
    if source.read(&mut [0])? != 0 {
        return Err(bad("oversized card return request"));
    }
    let number = |at| NonZeroU64::new(u64::from_le_bytes(request[at..at + 8].try_into().unwrap()))
        .ok_or_else(|| bad("invalid card return request"));
    let scope = Scope {
        pool: request[..16].try_into().unwrap(),
        dataset: request[16..32].try_into().unwrap(),
        holder: request[64..80].try_into().unwrap(),
        incarnation: number(80)?,
    };
    let grant = number(88)?;
    let opened = number(96)?;
    let owner = args.prepare_writer()?;
    let (seal, _) = owner.card_volume();
    if scope != owner.scope || seal != request[32..64] {
        return Err(bad("quorum card return does not match the recorded owner or roster"));
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (client, permit) = owner.recover_card_return(grant)?;
    let (_, closed) = rt.block_on(async {
        client.discover_block_service(scope, seal).await;
        replay_return(&client, permit).await
    })?;
    if closed <= opened {
        return Err(bad("non-advancing quorum return"));
    }
    let mut receipt = io::stdout().lock();
    receipt.write_all(&closed.get().to_le_bytes())?;
    receipt.flush()
}

pub(super) fn run(args: Args) -> io::Result<()> {
    if args.recover_return {
        return recover_return(args.owner);
    }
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
        // The extra identity is management-only, not part of the card frame grant.
        let mut ready = [0u8; 69];
        ready[..8].copy_from_slice(&opened.to_le_bytes());
        ready[8..16].copy_from_slice(&sectors.to_le_bytes());
        ready[16..36].copy_from_slice(&serial);
        ready[36] = 2; // Single-block quorum geometry, not a local RW grant.
        ready[37..53].copy_from_slice(&offer.scope.holder);
        ready[53..61].copy_from_slice(&offer.scope.incarnation.get().to_le_bytes());
        ready[61..69].copy_from_slice(&offer.serial.get().to_le_bytes());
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
