// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rustix::event::{poll, PollFd, PollFlags};
use std::{
    io::{self, Write},
    num::NonZeroU64 as Nz,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::{Holder, Scope};
use tidefs_pool_log::write_rpc::Client;
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
const WAIT: Duration = Duration::from_secs(24);
use tidefs_block_volume_adapter_daemon::delegated_device::observe_writer_recall;
use tidefs_delegation_rpc::{GrantOffer, VOLUME_BLOCK_BYTES as BLOCK};
use tidefs_guest_block::{serve_block_writer, StableIo};
use tidefs_local_member::DatasetId;
use tidefs_pool_log::write_rpc::BlockQueue;

struct GuestQueue<'a> {
    queue: BlockQueue<'a>,
    rt: tokio::runtime::Runtime,
    voter: u64,
    shutdown: Arc<AtomicBool>,
}
fn block(at: u64, len: usize) -> io::Result<usize> {
    if at % BLOCK as u64 != 0 || len != BLOCK {
        return Err(invalid("cluster guest requires an aligned 4 KiB request"));
    }
    usize::try_from(at / BLOCK as u64).map_err(|_| io::ErrorKind::InvalidInput.into())
}
impl StableIo for GuestQueue<'_> {
    fn read_at(&mut self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let n = block(at, len)?;
        let mut bytes = vec![0; BLOCK];
        self.voter = self
            .rt
            .block_on(self.queue.read_routed(self.voter, n, &mut bytes))?;
        Ok(bytes)
    }
    fn write_at(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        let n = block(at, bytes.len())?;
        let (voter, _) = self
            .rt
            .block_on(self.queue.write_routed(self.voter, n, bytes))
            .inspect_err(|_| {
                self.shutdown.store(true, Ordering::Release);
            })?;
        self.voter = voter;
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.queue.flush().map(|_| ())
    }
}

pub(super) fn run(
    socket: PathBuf,
    c: &Client,
    h: &Holder,
    o: GrantOffer,
    first: u64,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()> {
    let mut guest = GuestQueue {
        queue: c.attach_block_queue(h, o)?,
        rt: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
        voter: first,
        shutdown: shutdown.clone(),
    };
    let (scope, _) = h.principal();
    eprintln!("cluster guest block: writer serving; voter={first}");
    observe_writer_recall(c, h, o, first, shutdown, |stop| {
        serve_block_writer(
            &socket,
            (scope.pool, DatasetId(scope.dataset)),
            c.volume_bytes(),
            &mut guest,
            &stop,
        )
    })?;
    guest.queue.finish_quiesced(|| confirm(scope, o.serial))
}
fn confirm(scope: Scope, serial: Nz) -> io::Result<()> {
    let encode = |id: [u8; 16]| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let token = format!(
        "quiesced {} {} {} {} {serial}\n",
        encode(scope.pool),
        encode(scope.dataset),
        encode(scope.holder),
        scope.incarnation
    );
    {
        let mut out = io::stderr().lock();
        writeln!(
            out,
            "Confirm consumer fencing on stdin: {}",
            token.trim_end()
        )?;
        out.flush()?;
    }
    let input = io::stdin();
    let until = Instant::now() + WAIT;
    // One byte at a time: an incomplete line cannot extend the deadline.
    // Do not mix reads here with buffered reads of the controlling stream.
    for &expected in token.as_bytes() {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut fds = [PollFd::new(&input, PollFlags::IN)];
        if poll(
            &mut fds,
            Some(&rustix::event::Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos().into(),
            }),
        )? == 0
        {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut b = [0; 1];
        if rustix::io::read(&input, &mut b)? != 1 || b[0] != expected {
            return Err(invalid(
                "controller did not attest that all consumers are gone; grant retained",
            ));
        }
    }
    Ok(())
}
