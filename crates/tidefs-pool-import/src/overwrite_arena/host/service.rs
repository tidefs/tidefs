// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{credit::Credit, flags, invalid, io_grain, private_directory, receive, Lane, Packet, Work, RESPONSE};
#[cfg(feature = "compact-arena-qa")]
use super::{credit::ProtectedWrite, prepaid::Registered};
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
    #[cfg(feature = "compact-arena-qa")]
    traced: bool,
}

struct Active { socket: OwnedFd, pool: [u8; 16], grains: usize,
    #[cfg(feature = "compact-arena-qa")]
    timing: Option<super::timing::Row>,
}

struct Completion {
    result: io::Result<()>,
    #[cfg(feature = "compact-arena-qa")]
    worker: [u64; 2],
}

fn custody(
    locks: &Path, pid: Pid, pool: [u8; 16], supplied: &File,
    mut observe: impl FnMut(usize),
) -> io::Result<File> {
    let path = locks.join(hex_uuid(&pool));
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
    observe(1);
    let mut record = String::new();
    (&current).take(257).read_to_string(&mut record)?;
    if record.len() > 256 {
        return Err(invalid("arena worker peer is not the import owner"));
    }
    let owner = ImportProcess::decode(record.trim())?;
    observe(2);
    if !owner.authenticates(pid, || observe(3))? {
        return Err(invalid("arena worker peer is not the import owner"));
    }
    observe(4);
    Ok(current)
}

fn reply(socket: OwnedFd, status: u8, errno: i32) -> bool {
    let mut bytes = [0; RESPONSE];
    bytes[0] = status;
    bytes[4..].copy_from_slice(&errno.to_le_bytes());
    send(socket, &bytes, SendFlags::NOSIGNAL | SendFlags::DONTWAIT) == Ok(RESPONSE)
}

/// The configured number of workers is also the total lane slot count.
/// Each accepted job has its completion slot before it is sent to a worker.
/// The default caps do not reserve a job or payload credit for a peer.
pub fn serve(directory: &Path, locks: &Path, lane: Lane, workers: usize, per_pool: usize) -> io::Result<()> {
    serve_with(directory, locks, lane, workers, per_pool, io_grain::execute)
}

pub(super) fn serve_with(
    directory: &Path, locks: &Path, lane: Lane, workers: usize, per_pool: usize,
    execute: impl Fn(Lane, Work, &File, &File, &mut [u8]) -> io::Result<()> + Sync,
) -> io::Result<()> {
    serve_inner(directory, locks, lane, workers, per_pool,
        GRAIN_BYTES as usize,
        #[cfg(feature = "compact-arena-qa")]
        None,
        #[cfg(feature = "compact-arena-qa")]
        None,
        execute)
}

pub(super) fn serve_inner(
    directory: &Path, locks: &Path, lane: Lane, workers: usize, per_pool: usize,
    scratch_bytes: usize,
    #[cfg(feature = "compact-arena-qa")] protected: Option<ProtectedWrite>,
    #[cfg(feature = "compact-arena-qa")] trace: Option<super::timing::Trace>,
    execute: impl Fn(Lane, Work, &File, &File, &mut [u8]) -> io::Result<()> + Sync,
) -> io::Result<()> {
    private_directory(directory)?;
    private_directory(locks)?;
    if geteuid().as_raw() != 0 || !(2..=16).contains(&workers) || !(1..workers).contains(&per_pool) {
        return Err(invalid("arena lane requires root and 1 <= Pool cap < 2..16 host workers"));
    }
    #[cfg(feature = "compact-arena-qa")]
    if protected.is_some()
        && (lane != Lane::Write
            || workers != ProtectedWrite::HOST.jobs
            || per_pool != ProtectedWrite::LEADER.jobs)
    {
        return Err(invalid("protected compact WRITE requires its three-worker profile"));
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
    let (complete, results) = mpsc::sync_channel::<(usize, Completion)>(workers);
    let mut active: Vec<Option<Active>> = (0..workers).map(|_| None).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let execute = &execute;
            let queue = &queue;
            let complete = complete.clone();
            let wake_send = &wake_send;
            scope.spawn(move || {
                let mut bytes = vec![0; scratch_bytes];
                loop {
                    let item = queue.lock().expect("arena queue lock").recv();
                    let Ok((slot, job)) = item else { return; };
                    #[cfg(feature = "compact-arena-qa")]
                    let begin = super::timing::now_if(job.traced);
                    let result = execute(lane, job.work, &job.member, &job.body, &mut bytes);
                    let done = Completion { result,
                        #[cfg(feature = "compact-arena-qa")]
                        worker: [begin, super::timing::now_if(job.traced)],
                    };
                    drop(job);
                    if complete.send((slot, done)).is_err() { return; }
                    let _ = wake_send.send(&[1]);
                }
            });
        }
        drop(complete);
        let result = dispatch(&listener, &wake_receive, locks, lane, per_pool, &issue, &results, &mut active,
            #[cfg(feature = "compact-arena-qa")]
            protected.as_ref(),
            #[cfg(feature = "compact-arena-qa")]
            trace,
        );
        drop(issue);
        drop(results);
        result
    })
}

fn dispatch(listener: &OwnedFd, wake: &UnixDatagram, locks: &Path, lane: Lane, per_pool: usize,
    issue: &mpsc::SyncSender<(usize, Job)>, results: &mpsc::Receiver<(usize, Completion)>,
    active: &mut [Option<Active>],
    #[cfg(feature = "compact-arena-qa")] protected: Option<&ProtectedWrite>,
    #[cfg(feature = "compact-arena-qa")] mut trace: Option<super::timing::Trace>,
) -> io::Result<()> {
    let tick = Timespec { tv_sec: 1, tv_nsec: 0 };
    let mut arrivals = Vec::<Arrival>::with_capacity(HANDSHAKES);
    let mut per_pool_use = BTreeMap::<[u8; 16], Credit>::new();
    let mut host = Credit::default();
    // WRITE gets one extra grain buffer (not one extra worker). This
    // preserves every old single-grain configuration and lets an eligible
    // final worker accept one whole pair while the others run singles.
    let extra = usize::from(lane == Lane::Write);
    let host_cap = Credit {
        jobs: active.len(),
        grains: active.len() + extra,
    };
    let shared_pool_cap = Credit {
        jobs: per_pool,
        grains: per_pool + extra,
    };
    #[cfg(feature = "compact-arena-qa")]
    let host_cap = if protected.is_some() { ProtectedWrite::HOST } else { host_cap };
    #[cfg(feature = "compact-arena-qa")]
    let prepaid = protected.filter(|profile| profile.prepaid);
    #[cfg(feature = "compact-arena-qa")]
    let mut grants = BTreeMap::<[u8; 16], Registered>::new();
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
            let used = per_pool_use.get_mut(&done.pool).expect("charged Pool lane");
            used.release(done.grains);
            host.release(done.grains);
            if used.jobs == 0 { per_pool_use.remove(&done.pool); }
            let (status, errno) = match result.result {
                Ok(()) => (1, 0),
                Err(error) => (3, error.raw_os_error().unwrap_or(rustix::io::Errno::IO.raw_os_error())),
            };
            #[cfg(feature = "compact-arena-qa")]
            let response = super::timing::now_if(done.timing.is_some());
            let _sent = reply(done.socket, status, errno);
            #[cfg(feature = "compact-arena-qa")]
            if let (Some(row), Some(trace)) = (done.timing, &mut trace) {
                trace.record(row, result.worker, response, if _sent { status } else { 0 });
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
            #[cfg(feature = "compact-arena-qa")]
            if let Some(trace) = &trace {
                trace.hold_before_receive(arrival.pid)?;
            }
            #[cfg(feature = "compact-arena-qa")]
            let receive_at = super::timing::now_if(trace.is_some());
            let Ok(packet) = receive(&arrival.socket, lane) else { continue; };
            let (work, [member, record, body]) = match packet {
                Packet::Work(work, files) => (work, files),
                #[cfg(feature = "compact-arena-qa")]
                Packet::Register(pool, record) => {
                    let Some(cap) = prepaid.and_then(|profile| profile.cap(pool)) else { continue; };
                    let Ok(guard) = custody(locks, arrival.pid, pool, &record, |_| {}) else { continue; };
                    // Replacement already passed the exact import-record fence.
                    // Also wait for the broker to collect old terminal results.
                    if per_pool_use.contains_key(&pool)
                        || grants.get(&pool).is_some_and(|old| {
                            !matches!(old.retired_before(&record), Ok(true))
                        })
                    {
                        continue;
                    }
                    // The grant keeps the caller's unlocked record description
                    // for identity, not a shared lock that bars clean teardown.
                    drop(guard);
                    if let Ok(registered) = Registered::answer(arrival.socket, arrival.pid, record, cap) {
                        grants.insert(pool, registered);
                    }
                    continue;
                }
            };
            let pool = work.first.identity.pool;
            #[cfg(feature = "compact-arena-qa")]
            let mut custody_marks = trace.as_ref().and_then(|trace| trace.admission_marks());
            #[cfg(feature = "compact-arena-qa")]
            if let Some(marks) = &mut custody_marks { marks[0] = super::timing::now_if(true); }
            let Ok(custody) = custody(locks, arrival.pid, pool, &record, |_stage| {
                #[cfg(feature = "compact-arena-qa")]
                if let Some(marks) = &mut custody_marks { marks[_stage] = super::timing::now_if(true); }
            }) else { continue; };
            #[cfg(feature = "compact-arena-qa")]
            if prepaid.is_some() && !grants.get(&pool).is_some_and(|grant|
                matches!(grant.accepts(arrival.pid, &custody, work), Ok(true)))
            {
                // No exact terminal result: this mount must not retry a
                // posted body after losing its registration.
                continue;
            }
            let grains = work.grains();
            #[cfg(feature = "compact-arena-qa")]
            let pool_cap = protected.map_or(Some(shared_pool_cap), |profile| profile.cap(pool));
            #[cfg(not(feature = "compact-arena-qa"))]
            let pool_cap = Some(shared_pool_cap);
            let used = per_pool_use.get(&pool).copied().unwrap_or_default();
            if !host.fits(grains, host_cap) || !pool_cap.is_some_and(|cap| used.fits(grains, cap)) {
                // Release this offer's received files and service custody
                // before making Busy visible to its caller. This is not a
                // claim that another offer's queued rights have drained.
                drop((member, record, body, custody));
                #[cfg(feature = "compact-arena-qa")]
                let response = super::timing::now_if(trace.is_some());
                let _sent = reply(arrival.socket, 2, 0);
                #[cfg(feature = "compact-arena-qa")]
                if let Some(trace) = &mut trace {
                    trace.record(super::timing::Row::new(arrival.pid, work, receive_at, 0, custody_marks), [0; 2], response, if _sent { 2 } else { 0 });
                }
                continue;
            }
            let slot = active.iter().position(Option::is_none).expect("charged host job slot");
            host.charge(grains);
            per_pool_use.entry(pool).or_default().charge(grains);
            active[slot] = Some(Active { socket: arrival.socket, pool, grains,
                #[cfg(feature = "compact-arena-qa")]
                timing: trace.as_ref().map(|_| super::timing::Row::new(arrival.pid, work, receive_at, super::timing::now_if(true), custody_marks)),
            });
            issue.try_send((slot, Job { work, member, _custody: custody, body,
                #[cfg(feature = "compact-arena-qa")]
                traced: trace.is_some(),
            }))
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
