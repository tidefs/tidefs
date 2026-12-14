// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{flags, invalid, io_grain, private_directory, receive, Lane, Ticket, Work, RESPONSE};
use crate::{hex_uuid, ImportProcess};
use rustix::{event::{poll, PollFd, PollFlags, Timespec}, fs::{flock, FlockOperation},
    net::{accept_with, bind, listen, send, socket_with, sockopt::socket_peercred, AddressFamily,
        SendFlags, SocketAddrUnix, SocketType}, process::{geteuid, Pid}};
use std::{collections::BTreeMap, fs::{self, File, Permissions}, io::{self, Read},
    os::{fd::OwnedFd, unix::{fs::{MetadataExt, PermissionsExt}, net::UnixDatagram}}, path::Path,
    sync::{mpsc, Mutex}, time::{Duration, Instant}};
use tidefs_canonical_frame::overwrite_arena::GRAIN_BYTES;

const HANDSHAKES: usize = 32;
const BACKLOG: i32 = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(1);

struct Arrival { socket: OwnedFd, pid: Pid, expires: Instant }

struct Job {
    work: Work,
    member: File,
    _custody: File,
    body: File,
}

struct Active { socket: OwnedFd, work: Work, grains: usize }

#[derive(Default)]
struct Credit { jobs: usize, grains: usize }

impl Credit {
    fn fits(&self, grains: usize, limit: usize, extra: usize) -> bool {
        self.jobs < limit && self.grains + grains <= limit + extra
    }

    fn charge(&mut self, grains: usize) { self.jobs += 1; self.grains += grains; }
    fn release(&mut self, grains: usize) { self.jobs -= 1; self.grains -= grains; }
}

fn custody(locks: &Path, pid: Pid, ticket: Ticket, supplied: &File) -> io::Result<File> {
    let path = locks.join(hex_uuid(&ticket.identity.pool));
    let current = File::open(&path)?;
    let original = supplied.metadata()?;
    let exact = current.metadata()?;
    if !original.is_file() || exact.uid() != 0 || exact.mode() & 0o077 != 0
        || (original.dev(), original.ino()) != (exact.dev(), exact.ino())
    { return Err(invalid("arena worker import record differs")); }
    // Take service-side custody even if the submitting owner exits. A
    // replacement claim needs an exclusive lock on this inode first.
    flock(&current, FlockOperation::NonBlockingLockShared)?;
    let after = path.symlink_metadata()?;
    if !after.is_file() || (after.dev(), after.ino()) != (exact.dev(), exact.ino()) {
        return Err(invalid("arena worker import record was replaced"));
    }
    let mut record = String::new();
    (&current).take(257).read_to_string(&mut record)?;
    if record.len() > 256 || !ImportProcess::decode(record.trim())?.authenticates(pid)? {
        return Err(invalid("arena worker peer is not the import owner"));
    }
    Ok(current)
}

fn reply(socket: OwnedFd, status: u8, errno: i32) {
    let mut bytes = [0; RESPONSE];
    bytes[0] = status;
    bytes[4..].copy_from_slice(&errno.to_le_bytes());
    let _ = send(socket, &bytes, SendFlags::NOSIGNAL | SendFlags::DONTWAIT);
}

/// The configured number of workers is also the total lane slot count.
/// Each accepted job has its completion slot before it is sent to a worker.
/// A Pool cannot occupy the last slot needed by another Pool.
pub fn serve(directory: &Path, locks: &Path, lane: Lane, workers: usize, per_pool: usize) -> io::Result<()> {
    serve_with(directory, locks, lane, workers, per_pool, io_grain::execute)
}

pub(super) fn serve_with(
    directory: &Path, locks: &Path, lane: Lane, workers: usize, per_pool: usize,
    execute: impl Fn(Lane, Work, &File, &File, &mut [u8]) -> io::Result<()> + Sync,
) -> io::Result<()> {
    private_directory(directory)?;
    private_directory(locks)?;
    if geteuid().as_raw() != 0 || !(2..=16).contains(&workers) || !(1..workers).contains(&per_pool) {
        return Err(invalid("arena lane requires root and 1 <= Pool cap < 2..16 host workers"));
    }
    let path = directory.join(lane.name());
    let listener = socket_with(AddressFamily::UNIX, SocketType::SEQPACKET, flags(), None)?;
    bind(&listener, &SocketAddrUnix::new(&path)?)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    listen(&listener, BACKLOG)?;
    let (wake_receive, wake_send) = UnixDatagram::pair()?;
    wake_receive.set_nonblocking(true)?;
    wake_send.set_nonblocking(true)?;
    let (issue, queue) = mpsc::sync_channel::<(usize, Job)>(workers);
    let queue = Mutex::new(queue);
    let (complete, results) = mpsc::sync_channel::<(usize, io::Result<()>)>(workers);
    let mut active: Vec<Option<Active>> = (0..workers).map(|_| None).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let execute = &execute;
            let queue = &queue;
            let complete = complete.clone();
            let wake_send = &wake_send;
            scope.spawn(move || {
                let mut bytes = vec![0; GRAIN_BYTES as usize];
                loop {
                    let item = queue.lock().expect("arena queue lock").recv();
                    let Ok((slot, job)) = item else { return; };
                    if lane == Lane::Write { job.work.trace(b'W'); }
                    let result = execute(lane, job.work, &job.member, &job.body, &mut bytes);
                    if lane == Lane::Write { job.work.trace(b'D'); }
                    drop(job);
                    if complete.send((slot, result)).is_err() { return; }
                    let _ = wake_send.send(&[1]);
                }
            });
        }
        drop(complete);
        let result = dispatch(&listener, &wake_receive, locks, lane, per_pool, &issue, &results, &mut active);
        drop(issue);
        drop(results);
        result
    })
}

fn dispatch(listener: &OwnedFd, wake: &UnixDatagram, locks: &Path, lane: Lane, per_pool: usize,
    issue: &mpsc::SyncSender<(usize, Job)>, results: &mpsc::Receiver<(usize, io::Result<()>)>,
    active: &mut [Option<Active>],
) -> io::Result<()> {
    let tick = Timespec { tv_sec: 1, tv_nsec: 0 };
    let mut arrivals = Vec::<Arrival>::with_capacity(HANDSHAKES);
    let mut per_pool_use = BTreeMap::<[u8; 16], Credit>::new();
    let mut host = Credit::default();
    // WRITE gets one extra grain buffer (not one extra worker). This
    // preserves every old single-grain configuration and lets an eligible
    // final worker accept one whole pair while the others run singles.
    let extra = usize::from(lane == Lane::Write);
    loop {
        let (ready, packets) = {
            let mut polled = Vec::with_capacity(HANDSHAKES + 2);
            let accept = if arrivals.len() < HANDSHAKES { PollFlags::IN } else { PollFlags::empty() };
            polled.push(PollFd::new(listener, accept));
            polled.push(PollFd::new(wake, PollFlags::IN));
            polled.extend(arrivals.iter().map(|arrival| PollFd::new(&arrival.socket, PollFlags::IN)));
            match poll(&mut polled, Some(&tick)) {
                Ok(_) => {}, Err(rustix::io::Errno::INTR) => continue, Err(error) => return Err(error.into()),
            }
            (polled[0].revents().contains(PollFlags::IN), polled[2..].iter().map(|p| p.revents()).collect::<Vec<_>>())
        };
        while wake.recv(&mut [0]).is_ok() {}
        while let Ok((slot, result)) = results.try_recv() {
            let done = active[slot].take().expect("worker result for a reserved slot");
            let pool = done.work.first.identity.pool;
            let used = per_pool_use.get_mut(&pool).expect("charged Pool lane");
            used.release(done.grains);
            host.release(done.grains);
            if used.jobs == 0 { per_pool_use.remove(&pool); }
            if lane == Lane::Write { done.work.trace(b'R'); }
            match result {
                Ok(()) => reply(done.socket, 1, 0),
                Err(error) => reply(done.socket, 3, error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error())),
            }
        }
        let now = Instant::now();
        for index in (0..packets.len()).rev() {
            let event = packets[index];
            if !event.contains(PollFlags::IN) {
                if !event.is_empty() || now >= arrivals[index].expires { arrivals.swap_remove(index); }
                continue;
            }
            let arrival = arrivals.swap_remove(index);
            let Ok((work, [member, record, body])) = receive(&arrival.socket, lane) else { continue; };
            let pool = work.first.identity.pool;
            let Ok(custody) = custody(locks, arrival.pid, work.first, &record) else { continue; };
            let grains = work.grains();
            if !host.fits(grains, active.len(), extra)
                || !per_pool_use.get(&pool).is_none_or(|used| used.fits(grains, per_pool, extra))
            { reply(arrival.socket, 2, 0); continue; }
            let slot = active.iter().position(Option::is_none).expect("charged host job slot");
            host.charge(grains);
            per_pool_use.entry(pool).or_default().charge(grains);
            active[slot] = Some(Active { socket: arrival.socket, work, grains });
            if lane == Lane::Write { work.trace(b'A'); }
            issue.try_send((slot, Job { work, member, _custody: custody, body }))
                .map_err(|_| io::Error::other("arena lane lost a reserved worker slot"))?;
        }
        if ready {
            while arrivals.len() < HANDSHAKES {
                let socket = match accept_with(listener, flags()) {
                    Ok(socket) => socket, Err(rustix::io::Errno::AGAIN) => break,
                    Err(rustix::io::Errno::INTR) => continue, Err(error) => return Err(error.into()),
                };
                if let Ok(peer) = socket_peercred(&socket) {
                    if peer.uid.as_raw() == 0 { arrivals.push(Arrival { socket, pid: peer.pid, expires: now + HANDSHAKE_TIMEOUT }); }
                }
            }
        }
    }
}
