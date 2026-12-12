// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::{fcntl_getfl, OFlags},
    io::Errno,
};
use std::{
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, BorrowedFd},
        unix::net::UnixStream,
    },
};

/// The control owner supplies distinct, dedicated nonblocking eventfds in
/// counter mode. The worker is the sole reader of each kick and of stop.
pub struct FileQueueEvents {
    pub kick: File,
    pub call: File,
}
pub(crate) struct WorkerLane {
    pub kick: File,
    pub call: File,
    pub error: Option<File>,
}
impl From<FileQueueEvents> for WorkerLane {
    fn from(pair: FileQueueEvents) -> Self {
        Self {
            kick: pair.kick,
            call: pair.call,
            error: None,
        }
    }
}
// Queue errors are terminal. A full/broken notifier cannot replace the cause
// or turn a failed request into a successful used-ring publication.
fn observed<T>(result: Result<T>, error: Option<&mut File>) -> Result<T> {
    if include!("queue-error-notify.inc") {
        if let Some(fd) = error {
            let _ = fd.write_all(&1u64.to_ne_bytes());
        }
    }
    result
}
fn replace_call(lanes: &mut [Option<WorkerLane>; 2], i: usize, file: File) -> Result<()> {
    use crate::file_activation::event_id;
    if lanes[i].is_none() {
        return Err(invalid("cannot replace call for a stopped queue"));
    }
    let id = event_id(&file)?;
    for (j, lane) in lanes.iter().enumerate() {
        if let Some(lane) = lane {
            let own;
            let peer;
            let protected = if j == i {
                own = include!("live-call-own.inc");
                &own[..]
            } else {
                peer = include!("live-call-peer.inc");
                &peer[..]
            };
            for fd in protected.iter().flatten() {
                if event_id(fd)? == id {
                    return Err(invalid("aliased live call counter"));
                }
            }
        }
    }
    // All checks precede the swap. Never read or replay the old eventfd.
    lanes[i].as_mut().expect("checked active lane").call = file;
    Ok(())
}
enum Next {
    Stop,
    Serve,
    Wait,
}
fn next(stop: bool, again: bool, high: bool, normal: bool) -> Next {
    include!("file-wake.inc")
}

pub(super) enum Source<'a> {
    Stop(&'a File),
    Control(&'a UnixStream),
}
impl AsFd for Source<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Stop(f) => f.as_fd(),
            Self::Control(s) => s.as_fd(),
        }
    }
}
enum StopAction {
    Refuse,
    Quiet,
    Answer,
}

impl<N: FileNamespace> FileExport<N> {
    /// Drive both queues until stop is readable or service fails. This consumes
    /// the export: return (including error) drops the mapping, lookup credits
    /// and worker fds before the caller can acknowledge detach. A call failure
    /// does not undo a used-index store. No notification suppression negotiated.
    pub fn run_until_stop(
        self,
        hiprio: FileQueueEvents,
        requests: FileQueueEvents,
        stop: File,
    ) -> Result<FileQueueBases> {
        if !fcntl_getfl(&stop)?.contains(OFlags::NONBLOCK) {
            return Err(invalid("file stop eventfd must be nonblocking"));
        }
        self.drive(hiprio.into(), requests.into(), Source::Stop(&stop), None)
    }
    pub(crate) fn run_on_control(
        self,
        hiprio: WorkerLane,
        requests: WorkerLane,
        socket: &UnixStream,
        recall: Option<&File>,
    ) -> Result<FileQueueBases> {
        self.drive(hiprio, requests, Source::Control(socket), recall)
    }
}

/// Shared split-ring lifecycle. The storage dispatch may differ, but its RAM
/// borrow begins and ends inside a visit and cannot cross a stop reply.
pub(super) trait FileWorker: Sized {
    fn live_memory(&self) -> Result<&MmapRegion<()>>;
    fn rings(&self) -> [&FileRing; 2];
    fn step_forget(&mut self) -> Result<u16>;
    fn step_lookup(&mut self) -> Result<u16>;
    fn destroyed(&self) -> bool;

    // Only named attachments use this result to qualify clean Pool export.
    fn needs_clean_detach(&self) -> bool {
        false
    }

    fn service_turn(&mut self) -> Result<FileTurn> {
        include!("file-service-turn.inc")
    }

    fn drive(
        mut self,
        hiprio: WorkerLane,
        requests: WorkerLane,
        source: Source<'_>,
        recall: Option<&File>,
    ) -> Result<FileQueueBases> {
        let map = self.live_memory()?;
        // Split rings without EVENT_IDX: the device owns used.flags. Never
        // wait on a kick that a preexisting NO_NOTIFY flag tells the guest to omit.
        for ring in self.rings() {
            if index(map, ring.layout.used)? != 0 {
                return Err(invalid("file worker requires unsuppressed kicks"));
            }
        }
        for fd in [&hiprio.kick, &hiprio.call, &requests.kick, &requests.call] {
            if !fcntl_getfl(fd)?.contains(OFlags::NONBLOCK) {
                return Err(invalid("file queue eventfd must be nonblocking"));
            }
        }
        let zero = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut again = true;
        let mut lanes = [Some(hiprio), Some(requests)];
        let mut reported = [false; 2];
        loop {
            // Compact the active kicks into a stack array. A stopped descriptor
            // is not polled, drained or used for notifications again.
            let mut fds = std::array::from_fn::<_, 4, _>(|_| PollFd::new(&source, PollFlags::IN));
            let mut count = 1;
            let mut indices = [None; 2];
            for (i, lane) in lanes.iter().enumerate() {
                if let Some(e) = lane {
                    fds[count] = PollFd::new(&e.kick, PollFlags::IN);
                    indices[i] = Some(count);
                    count += 1;
                }
            }
            let recall_index = recall.map(|fd| {
                let i = count;
                fds[i] = PollFd::new(fd, PollFlags::IN);
                count += 1;
                i
            });
            match poll(&mut fds[..count], again.then_some(&zero)) {
                Ok(_) => (),
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            };
            if recall_index.is_some_and(|i| !fds[i].revents().is_empty()) {
                if self.needs_clean_detach() {
                    return Err(io::Error::other(
                        "named guest stopped without a clean detach",
                    ));
                }
                return Ok(FileQueueBases {
                    hiprio: self.rings()[0].base,
                    requests: self.rings()[1].base,
                });
            }
            let s = fds[0].revents();
            let [h, r] = indices.map(|ix| ix.map_or(PollFlags::empty(), |j| fds[j].revents()));
            let high = h.contains(PollFlags::IN);
            let normal = r.contains(PollFlags::IN);
            let action = next(s.contains(PollFlags::IN), again, high, normal);
            if matches!(action, Next::Stop) {
                let bases = FileQueueBases {
                    hiprio: self.rings()[0].base,
                    requests: self.rings()[1].base,
                };
                let Source::Control(socket) = source else {
                    return Ok(bases);
                };
                use crate::file_control::{runtime_request, RuntimeRequest};
                let (i, get) = match runtime_request(socket)? {
                    None if self.needs_clean_detach() => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "VMM disconnected before reporting both queue cursors",
                        ));
                    }
                    None => return Ok(bases),
                    Some(RuntimeRequest::AnsweredFeatures) => continue,
                    Some(RuntimeRequest::Stop { index, get }) => (index, get),
                    Some(RuntimeRequest::Call { index, file }) => {
                        replace_call(&mut lanes, index, file)?;
                        again = true;
                        continue;
                    }
                };
                let stop = include!("stop-action.inc");
                if matches!(stop, StopAction::Refuse) {
                    return Err(invalid("queue already reported"));
                }
                let cursor = if i == 0 { bases.hiprio } else { bases.requests };
                let answer = matches!(stop, StopAction::Answer);
                let last = reported[1 - i];
                reported[i] = answer;
                include!("terminal-release.inc");
                again = true;
                continue;
            }
            if (s | h | r).intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL) {
                return Err(invalid("file queue event disconnected"));
            }
            if matches!(action, Next::Wait) {
                continue;
            }
            // Clear observed hints before scanning, never between an empty scan
            // and its blocking poll. A counter is not a request count.
            let mut tick = [0; 8];
            for (lane, signaled) in lanes.iter_mut().zip([high, normal]) {
                if let Some(e) = lane.as_mut().filter(|_| signaled) {
                    observed(e.kick.read_exact(&mut tick), e.error.as_mut())?;
                }
            }
            let old_h = self.rings()[0].base;
            let old_r = self.rings()[1].base;
            let visit = (|| -> Result<FileTurn> { Ok(include!("stop-visits.inc")) })();
            // A failed high-priority visit short-circuits the ordinary queue;
            // its error is the outer result. Ordinary errors live in FileTurn.
            let turn = observed(visit, lanes[0].as_mut().and_then(|e| e.error.as_mut()))?;
            let moved_h = turn.hiprio != old_h;
            let moved_r = turn.requests.as_ref().is_ok_and(|&n| n != old_r);
            let one = 1u64.to_ne_bytes();
            // Both successful lanes get their notification attempt even if one
            // call fd fails. A completed hiprio visit survives an ordinary error.
            let notify = |lane: &mut Option<WorkerLane>, moved: bool| match lane
                .as_mut()
                .filter(|_| moved)
            {
                Some(e) => observed(e.call.write_all(&one), e.error.as_mut()),
                None => Ok(()),
            };
            let h_call = notify(&mut lanes[0], moved_h);
            let r_call = notify(&mut lanes[1], moved_r);
            let requests = observed(
                turn.requests,
                lanes[1].as_mut().and_then(|e| e.error.as_mut()),
            );
            h_call?;
            r_call?;
            requests?;
            again = moved_h || moved_r;
        }
    }
}

impl<N: FileNamespace> FileWorker for FileExport<N> {
    fn live_memory(&self) -> Result<&MmapRegion<()>> {
        self.live
            .as_ref()
            .map(|(m, _)| m)
            .ok_or_else(lookup::closed)
    }

    fn rings(&self) -> [&FileRing; 2] {
        [&self.hiprio, &self.requests]
    }

    fn step_forget(&mut self) -> Result<u16> {
        FileExport::step_forget(self)
    }

    fn step_lookup(&mut self) -> Result<u16> {
        FileExport::step_lookup(self)
    }

    fn destroyed(&self) -> bool {
        self.phase == SessionPhase::Destroyed
    }
}
