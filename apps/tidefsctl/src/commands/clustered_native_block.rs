// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Private holder for the native blk-mq mailbox. Neither this process nor its
//! kernel disk may open the underlying member. RPC operands belong to BlockQueue.
use super::super::quorum_holder::{acquire, return_grant, routing_error};
use super::clustered_guest::confirm;
use crate::commands::cluster::quorum::block_deployment::BlockOwnerArgs;
use rustix::event::{self, PollFd, PollFlags};
use std::{
    future::Future, io,
    sync::{Arc, atomic::{AtomicBool, Ordering}}, thread, time::{Duration, Instant},
};
use tidefs_block_volume_adapter_daemon::{
    delegated_device::observe_native_block_recall,
    signal_shutdown::install_signal_shutdown_thread,
};
use tidefs_delegation_rpc::{Access, GrantOffer, Holder, VOLUME_BLOCK_BYTES as BLOCK};
use tidefs_pool_log::write_rpc::{BlockQueue, Client};
use tidefs_linux_fsverity::native_block_mailbox::{Arm, Mailbox, FLUSH, READ, WRITE};

fn publish(mailbox: &Mailbox, holder: &Holder, offer: GrantOffer, seq: u64) -> io::Result<()> {
    let until = Instant::now() + Duration::from_millis(250);
    loop {
        let result = holder.publish_attachment(offer, || mailbox.try_publish(seq))
            .map_err(|_| io::ErrorKind::PermissionDenied)?;
        match result {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                thread::sleep(Duration::from_micros(250));
            }
            _ => return result,
        }
    }
}

fn serve(mailbox: &Mailbox, client: &Client, holder: &Holder, offer: GrantOffer, mut slot: u64,
         shutdown: Arc<AtomicBool>, rt: &tokio::runtime::Runtime) -> io::Result<()> {
    let mut queue = client.attach_block_queue(holder, offer)?;
    // After any ARM attempt, errors are ambiguous until the kernel reports
    // a drain. Dropping this lifetime pin deliberately retains grant custody.
    mailbox.arm(Arm {
        pool: offer.scope.pool,
        volume: offer.scope.dataset,
        grant: offer.serial.get(),
        lifetime: offer.scope.incarnation.get(),
        capacity: client.volume_bytes(),
    })?;
    eprintln!("cluster native block: writer serving; voter={slot}");
    let loop_result = observe_native_block_recall(client, holder, offer, slot, shutdown, || {
        let _ = mailbox.stop();
    }, |stop| {
        let mut last = 0u64;
        let quantum = event::Timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        while !stop.load(Ordering::Acquire) {
            let mut fds = [PollFd::new(mailbox, PollFlags::IN)];
            match event::poll(&mut fds, Some(&quantum)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) if fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR) => break,
                Ok(_) => (),
                Err(e) => return Err(e.into()),
            }
            let mut req = mailbox.take()?;
            if Some(req.seq) != last.checked_add(1) || req.lifetime != offer.scope.incarnation.get()
                || req.status != 0 || req.pad != 0 {
                return Err(io::Error::other("native mailbox command identity mismatch"));
            }
            last = req.seq;
            match req.kind {
                READ | WRITE if req.len as usize == BLOCK && req.offset % BLOCK as u64 == 0 => {
                    let block = usize::try_from(req.offset / BLOCK as u64).map_err(io::Error::other)?;
                    // Reserve time for failure, rather than keep submitting after
                    // the kernel's 20 s ownership interval. Cancellation saves
                    // the write operand; cleanup may look up its receipt only.
                    let budget = Duration::from_secs(15);
                    slot = if req.kind == READ {
                        rt.block_on(async {
                            bounded(&stop, budget, queue.read_routed(slot, block, &mut req.body)).await
                        })?
                    } else {
                        rt.block_on(async {
                            bounded(&stop, budget, queue.write_routed(slot, block, &req.body)).await
                        })?.0
                    };
                }
                FLUSH if req.len == 0 && req.offset == 0 => { queue.flush()?; }
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
            if stop.load(Ordering::Acquire) { break; }
            mailbox.stage(req)?;
            publish(mailbox, holder, offer, last)?;
        }
        mailbox.stop()
    });
    mailbox.stop()?;
    // Do not retry the data operation. A missing receipt is not a rejection.
    if queue.pending() {
        rt.block_on(reconcile(client, &mut queue, slot))?;
    }
    mailbox.drain()?;
    queue.finish_quiesced(|| confirm(offer.scope, offer.serial))?;
    if let Err(e) = loop_result { eprintln!("cluster native block: stopped after {e}"); }
    Ok(())
}

async fn bounded<T>(stop: &AtomicBool, duration: Duration, work: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::select! {
        biased;
        () = async {
            while !stop.load(Ordering::Acquire) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => Err(io::Error::other("native attachment closing")),
        outcome = tokio::time::timeout(duration, work) => outcome.map_err(|_| io::ErrorKind::TimedOut)?,
    }
}

async fn reconcile(client: &Client, queue: &mut BlockQueue<'_>, slot: u64) -> io::Result<()> {
    tokio::time::timeout(Duration::from_secs(8), async {
        for voter in client.route_slots(slot)? {
            match queue.reconcile(voter).await {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => (),
                Err(e) if routing_error(&e) => (),
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("native write unresolved; grant retained"))
    }).await.map_err(|_| io::ErrorKind::TimedOut)?
}

pub(super) fn run(args: BlockOwnerArgs) -> io::Result<()> {
    let endpoint = Mailbox::open()?;
    let owner = args.prepare_writer()?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let signal = install_signal_shutdown_thread("cluster native block", shutdown.clone()).map_err(io::Error::other)?;
    let result = (|| {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        rt.block_on(owner.discover());
        let (client, holder) = owner.start()?;
        let (slot, offer) = rt.block_on(acquire(&client, &holder, Access::Write, 1))?;
        serve(&endpoint, &client, &holder, offer, slot, shutdown, &rt)?;
        let index = rt.block_on(return_grant(&client, &holder, offer, slot))?;
        eprintln!("cluster native block: writer grant returned at committed index {index}");
        Ok(())
    })();
    signal.finish();
    result
}
