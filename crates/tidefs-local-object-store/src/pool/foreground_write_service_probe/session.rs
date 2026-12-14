// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::super::checkpoint_service_probe::{receive_packet, socket, WORKERS};
use super::*;
use rustix::event::{poll, PollFd, PollFlags};
use rustix::net::{
    accept_with, bind, connect, listen, shutdown, Shutdown, SocketAddrUnix, SocketFlags,
};
use std::os::fd::OwnedFd;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};

// A connected but idle Pool consumes a channel, never a worker grant.
const CHANNELS: usize = 4;
const RESPONSE: usize = REQUEST + 1;
const READY: u8 = 1;
const BUSY: u8 = 2;

pub struct WriteSession(OwnedFd);

impl WriteSession {
    pub fn connect(path: &Path) -> io::Result<Self> {
        let fd = socket()?;
        connect(&fd, &SocketAddrUnix::new(path)?)?;
        Ok(Self(fd))
    }

    pub fn submit(
        self,
        bytes: &[u8],
        codec: Codec,
        mode: WriteProbe,
    ) -> io::Result<WriteSessionJob> {
        let request = write_packet(self.0.as_fd(), bytes, codec, mode)?;
        Ok(WriteSessionJob {
            session: self,
            request,
        })
    }
}

pub struct WriteSessionJob {
    session: WriteSession,
    request: [u8; REQUEST],
}

impl WriteSessionJob {
    pub fn completion_fd(&self) -> BorrowedFd<'_> {
        self.session.0.as_fd()
    }

    pub fn collect(self) -> io::Result<(WriteSession, Option<Vec<u8>>)> {
        let (reply, mut files) =
            receive_packet::<RESPONSE>(self.completion_fd(), RecvFlags::DONTWAIT)?;
        if reply[1..] != self.request {
            return Err(invalid("foreign prepared write on persistent session"));
        }
        let result = match (reply[0], files.len()) {
            (BUSY, 0) => None,
            (READY, 1) => Some(read_sealed(
                File::from(files.pop().unwrap()),
                WRITE_BYTES + 2,
            )?),
            _ => return Err(invalid("invalid persistent write disposition")),
        };
        Ok((self.session, result))
    }
}

struct Peer {
    fd: OwnedFd,
    active: Mutex<bool>,
}

struct Job {
    peer: Arc<Peer>,
    request: [u8; REQUEST],
    input: File,
}

fn response(request: [u8; REQUEST], kind: u8) -> [u8; RESPONSE] {
    let mut packet = [0; RESPONSE];
    packet[0] = kind;
    packet[1..].copy_from_slice(&request);
    packet
}

fn dispatch(peer: &Arc<Peer>, held: &AtomicUsize, jobs: &mpsc::SyncSender<Job>) -> io::Result<()> {
    let (request, mut files) = receive::<REQUEST>(peer.fd.as_fd(), 1, RecvFlags::DONTWAIT)?;
    let input = File::from(files.pop().unwrap());
    let mut active = peer.active.lock().unwrap();
    if *active {
        return Err(invalid("a persistent write session already has a job"));
    }
    if held
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < WORKERS).then_some(n + 1)
        })
        .is_err()
    {
        drop(input);
        return send(peer.fd.as_fd(), &response(request, BUSY), &[]);
    }
    *active = true;
    if jobs
        .try_send(Job {
            peer: Arc::clone(peer),
            request,
            input,
        })
        .is_err()
    {
        held.fetch_sub(1, Ordering::Release);
        return Err(invalid("admitted write exceeded bounded worker queue"));
    }
    Ok(())
}

/// Private finite QA listener. Connections have one in-flight request
/// each. The two workers are shared across connections, not pinned to one.
pub fn serve_write_sessions(
    path: &Path,
    accepts: usize,
    hold: impl Fn(&[u8]) -> io::Result<()> + Sync,
    prepare: impl Fn(Codec, &[u8]) -> io::Result<Vec<u8>> + Sync,
) -> io::Result<()> {
    serve_sessions(path, accepts, hold, prepare, None)
}

pub fn serve_profiled_write_sessions(
    path: &Path,
    accepts: usize,
    hold: impl Fn(&[u8]) -> io::Result<()> + Sync,
    prepare: impl Fn(Codec, &[u8]) -> io::Result<Vec<u8>> + Sync,
    samples: &mpsc::SyncSender<profile::Sample>,
) -> io::Result<()> {
    serve_sessions(path, accepts, hold, prepare, Some(samples))
}

fn serve_sessions(
    path: &Path,
    mut accepts: usize,
    hold: impl Fn(&[u8]) -> io::Result<()> + Sync,
    prepare: impl Fn(Codec, &[u8]) -> io::Result<Vec<u8>> + Sync,
    samples: Option<&mpsc::SyncSender<profile::Sample>>,
) -> io::Result<()> {
    let listener = socket()?;
    bind(&listener, &SocketAddrUnix::new(path)?)?;
    listen(&listener, CHANNELS as i32)?;
    let held = AtomicUsize::new(0);
    let (jobs, ready) = mpsc::sync_channel::<Job>(WORKERS);
    let ready = Mutex::new(ready);
    std::thread::scope(|scope| {
        for _ in 0..WORKERS {
            let (ready, held, hold, prepare) = (&ready, &held, &hold, &prepare);
            scope.spawn(move || loop {
                let next = ready.lock().unwrap().recv();
                let Ok(Job {
                    peer,
                    request,
                    input,
                }) = next
                else {
                    break;
                };
                if samples.is_some() {
                    profile::start();
                }
                let result = prepare_image(peer.fd.as_fd(), request, input, hold, prepare);
                let mut active = peer.active.lock().unwrap();
                held.fetch_sub(1, Ordering::Release);
                let sent = result.and_then(|image| match image {
                    Some(image) => measure(Stage::SendOutput, || {
                        send(peer.fd.as_fd(), &response(request, READY), &[image.as_fd()])
                    }),
                    None => Ok(()),
                });
                if let Some(samples) = samples {
                    let _ = samples.try_send(profile::take().unwrap());
                }
                *active = false;
                if sent.is_err() {
                    let _ = shutdown(&peer.fd, Shutdown::Both);
                }
            });
        }
        let result = (|| {
            let mut peers: Vec<Arc<Peer>> = Vec::with_capacity(CHANNELS);
            while accepts != 0 || !peers.is_empty() {
                let listening = accepts != 0;
                let (incoming, events) = {
                    let mut watches = Vec::with_capacity(CHANNELS + 1);
                    if listening {
                        watches.push(PollFd::new(&listener, PollFlags::IN));
                    }
                    watches.extend(
                        peers
                            .iter()
                            .map(|peer| PollFd::new(&peer.fd, PollFlags::IN)),
                    );
                    match poll(&mut watches, None) {
                        Err(rustix::io::Errno::INTR) => continue,
                        other => {
                            other?;
                        }
                    }
                    let incoming = listening && watches[0].revents().contains(PollFlags::IN);
                    let events = watches[usize::from(listening)..]
                        .iter()
                        .map(PollFd::revents)
                        .collect::<Vec<_>>();
                    (incoming, events)
                };
                for (i, event) in events.into_iter().enumerate().rev() {
                    if event.is_empty() {
                        continue;
                    }
                    if !event.contains(PollFlags::IN) || dispatch(&peers[i], &held, &jobs).is_err()
                    {
                        let dead = peers.swap_remove(i);
                        let _ = shutdown(&dead.fd, Shutdown::Both);
                    }
                }
                if incoming {
                    let fd = accept_with(&listener, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK)?;
                    accepts -= 1;
                    if peers.len() < CHANNELS {
                        peers.push(Arc::new(Peer {
                            fd,
                            active: Mutex::new(false),
                        }));
                    }
                }
            }
            Ok(())
        })();
        drop(jobs);
        result
    })
}
