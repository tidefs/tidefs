// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Narrow, blocking vhost-user receiver. Only fresh, preauthorized peers; no
//! reply-ack, in-band events, migration or reconfiguration while running.
use crate::{invalid, Result};
use rustix::net::{recvmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags};
use std::{
    fs::File,
    io::{self, IoSliceMut, Write},
    mem::MaybeUninit,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

const DEVICE: u64 = (1 << 32) | (1 << 30); // VERSION_1 + VHOST_USER_F_PROTOCOL_FEATURES
const PROTOCOL: u64 = 1; // MQ
#[derive(Clone, Copy)]
enum Cmd {
    GetFeatures,
    SetFeatures,
    Owner,
    Memory,
    Num,
    Addr,
    Base,
    GetBase,
    Kick,
    Call,
    ErrFd,
    GetProtocol,
    SetProtocol,
    Queues,
    Enable,
}
/// A fully framed request, not permission to map RAM or start a worker.
#[derive(Debug)]
pub enum FileSetupMessage {
    Memory {
        body: [u8; 40],
        file: File,
    },
    Num([u8; 8]),
    Addr([u8; 40]),
    Base([u8; 8]),
    Kick {
        index: u8,
        file: File,
    },
    Call {
        index: u8,
        file: File,
    },
    ProvisionalCall {
        index: u8,
        file: File,
    },
    ErrorNotifier {
        index: u8,
        file: File,
        provisional: bool,
    },
    Enable {
        index: u8,
        enabled: bool,
    },
}
struct Frame {
    code: u32,
    cmd: Cmd,
    body: [u8; 40],
    file: Option<File>,
}
const SETUP_CAP: Duration = Duration::from_secs(10);
#[derive(Copy, Clone)]
enum ControlBudget {
    Runtime,
    Setup(Instant),
    Retired(Instant),
}
#[derive(Copy, Clone)]
enum ControlSite {
    NextMessage,
    FirstByte,
    HeaderTail,
    BodyTail,
    ReplyWrite,
    Delivery,
    SocketRelease,
}
impl ControlSite {
    fn context(self) -> (bool, &'static str) {
        include!("control-site.inc")
    }
}
enum Allowance {
    Unbounded,
    Wait(Duration),
    Finished,
}
enum Readiness {
    Blocking,
    Nonblocking,
    Finished,
}
impl ControlBudget {
    fn allowance(self, site: ControlSite) -> Result<Allowance> {
        let (first, label) = site.context();
        let remaining = match self {
            Self::Runtime => Duration::ZERO,
            Self::Setup(end) | Self::Retired(end) => end.saturating_duration_since(Instant::now()),
        };
        include!("control-deadline.inc")
    }
    // Finished means idle retirement, not a setup timeout. For bounded phases
    // poll may wake late; sample the same deadline again before nonblocking I/O.
    fn ready(
        self,
        sock: &UnixStream,
        events: rustix::event::PollFlags,
        site: ControlSite,
    ) -> Result<Readiness> {
        use rustix::event::{poll, PollFd, Timespec};
        loop {
            match self.allowance(site)? {
                Allowance::Unbounded => return Ok(Readiness::Blocking),
                Allowance::Finished => return Ok(Readiness::Finished),
                Allowance::Wait(remaining) => {
                    let ts = Timespec::try_from(remaining)
                        .map_err(|_| invalid("invalid control timeout"))?;
                    match poll(&mut [PollFd::new(sock, events)], Some(&ts)) {
                        Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                        Err(e) => return Err(e.into()),
                        Ok(_) => {
                            return Ok(if matches!(self.allowance(site)?, Allowance::Finished) {
                                Readiness::Finished
                            } else {
                                Readiness::Nonblocking
                            })
                        }
                    }
                }
            }
        }
    }
}
fn fragment(
    sock: &UnixStream,
    buf: &mut [u8],
    site: ControlSite,
    budget: ControlBudget,
) -> Result<(usize, Option<File>)> {
    let mut control = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut aux = RecvAncillaryBuffer::new(&mut control);
    let rx = loop {
        let mut flags = RecvFlags::CMSG_CLOEXEC;
        let nonblocking = match budget.ready(sock, rustix::event::PollFlags::IN, site)? {
            Readiness::Finished => return Ok((0, None)),
            Readiness::Blocking => false,
            Readiness::Nonblocking => true,
        };
        if nonblocking {
            flags |= RecvFlags::DONTWAIT;
        }
        match recvmsg(sock, &mut [IoSliceMut::new(buf)], &mut aux, flags) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(rustix::io::Errno::AGAIN) if nonblocking => continue,
            r => break r?,
        }
    };
    if rx
        .flags
        .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
    {
        return Err(invalid("truncated control fragment"));
    }
    let mut file = None;
    for msg in aux.drain() {
        match msg {
            RecvAncillaryMessage::ScmRights(fds) if matches!(site, ControlSite::FirstByte) => {
                for fd in fds {
                    if file.is_some() {
                        return Err(invalid("extra control descriptor"));
                    }
                    file = Some(File::from(fd));
                }
            }
            _ => return Err(invalid("unexpected ancillary data")),
        }
    }
    Ok((rx.bytes, file))
}
fn tail(
    sock: &UnixStream,
    mut buf: &mut [u8],
    budget: ControlBudget,
    site: ControlSite,
) -> Result<()> {
    while !buf.is_empty() {
        let (n, _) = fragment(sock, buf, site, budget)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "incomplete control frame",
            ));
        }
        buf = &mut buf[n..];
    }
    Ok(())
}
fn frame(sock: &UnixStream, budget: ControlBudget) -> Result<Option<Frame>> {
    let mut h = [0; 12];
    let (n, file) = fragment(sock, &mut h[..1], ControlSite::FirstByte, budget)?;
    if n == 0 {
        return Ok(None);
    }
    tail(sock, &mut h[1..], budget, ControlSite::HeaderTail)?;
    let word = |i: usize| u32::from_ne_bytes(h[i..i + 4].try_into().unwrap());
    let code = word(0);
    let (cmd, len, right) = include!("control-shape.inc")
        .ok_or_else(|| invalid("unsupported vhost-user file request"))?;
    if !(include!("control-header.inc")) {
        return Err(invalid("wrong control flags, length or descriptor count"));
    }
    let mut body = [0; 40];
    tail(
        sock,
        &mut body[..len as usize],
        budget,
        ControlSite::BodyTail,
    )?;
    Ok(Some(Frame {
        code,
        cmd,
        body,
        file,
    }))
}
fn reply(sock: &UnixStream, code: u32, value: u64, budget: ControlBudget) -> Result<()> {
    let mut buf = [0; 20];
    buf[..4].copy_from_slice(&code.to_ne_bytes());
    buf[4..8].copy_from_slice(&5u32.to_ne_bytes());
    buf[8..12].copy_from_slice(&8u32.to_ne_bytes());
    buf[12..].copy_from_slice(&value.to_ne_bytes());
    use rustix::net::{send, SendFlags};
    let mut tail = &buf[..];
    while !tail.is_empty() {
        let nonblocking =
            match budget.ready(sock, rustix::event::PollFlags::OUT, ControlSite::ReplyWrite)? {
                Readiness::Finished => return Err(invalid("unexpected retired setup reply")),
                Readiness::Blocking => false,
                Readiness::Nonblocking => true,
            };
        let mut flags = SendFlags::NOSIGNAL;
        if nonblocking {
            flags |= SendFlags::DONTWAIT;
        }
        match send(sock, tail, flags) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short setup reply",
                ))
            }
            Ok(n) => tail = &tail[n..],
            Err(rustix::io::Errno::INTR) => continue,
            Err(rustix::io::Errno::AGAIN) if nonblocking => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

pub(crate) enum RuntimeRequest {
    AnsweredFeatures,
    Call { index: usize, file: File },
    Stop { index: usize, get: bool },
}
// GET's num is an output field: never take the cursor from the peer's request.
pub(crate) fn runtime_request(socket: &UnixStream) -> Result<Option<RuntimeRequest>> {
    runtime_frame(socket, ControlBudget::Runtime)
}
fn runtime_frame(socket: &UnixStream, budget: ControlBudget) -> Result<Option<RuntimeRequest>> {
    let Some(f) = frame(socket, budget)? else {
        return Ok(None);
    };
    if let Some(offer) = include!("live-feature-offer.inc") {
        reply(socket, f.code, offer, budget)?;
        return Ok(Some(RuntimeRequest::AnsweredFeatures));
    }
    let b: [u8; 8] = f.body[..8].try_into().unwrap();
    if matches!(f.cmd, Cmd::Call) {
        let value = u64::from_ne_bytes(b);
        if value > 1 {
            return Err(invalid("unknown live call index or NOFD"));
        }
        return Ok(Some(RuntimeRequest::Call {
            index: value as usize,
            file: f
                .file
                .ok_or_else(|| invalid("missing live call descriptor"))?,
        }));
    }
    let i = u32::from_ne_bytes(b[..4].try_into().unwrap());
    let n = u32::from_ne_bytes(b[4..].try_into().unwrap());
    let get = match f.cmd {
        Cmd::GetBase => true,
        Cmd::Enable if n == 0 => false,
        _ => return Err(invalid("unsupported runtime file control")),
    };
    if i > 1 {
        return Err(invalid("unknown queue in stop request"));
    }
    Ok(Some(RuntimeRequest::Stop {
        index: i as usize,
        get,
    }))
}
enum TerminalStep {
    Wait,
    Reject,
    Done,
}
/// QEMU may post a final call fd per queue after fetching both cursors. The
/// export and its memory are already gone. These fds are never read, written,
/// installed or acknowledged. A peer which sends nothing need not close.
pub(crate) fn retired_calls(socket: &UnixStream) -> Result<()> {
    let cap = Duration::from_secs(1);
    let until = Instant::now() + socket.read_timeout()?.unwrap_or(cap).min(cap);
    let mut previous = None;
    loop {
        let (index, file) = match runtime_frame(socket, ControlBudget::Retired(until))? {
            None => return Ok(()),
            Some(RuntimeRequest::Call { index, file }) => (index, file),
            Some(_) => return Err(invalid("expected terminal call notifier")),
        };
        crate::file_activation::event_id(&file)?;
        drop(file);
        match include!("terminal-call.inc") {
            TerminalStep::Reject => return Err(invalid("duplicate terminal notifier")),
            TerminalStep::Done => return Ok(()),
            TerminalStep::Wait => previous = Some(index),
        }
    }
}
pub(crate) fn send_base(mut socket: &UnixStream, i: usize, base: u16) -> Result<()> {
    let mut b = [0; 20];
    for (n, field) in [11, 5, 8, i as u32, u32::from(base)]
        .into_iter()
        .enumerate()
    {
        b[4 * n..4 * n + 4].copy_from_slice(&field.to_ne_bytes());
    }
    socket.write_all(&b)
}

/// Owns the sole reader on an already authenticated control connection. The
/// caller chooses peer authorization, timeouts and the trusted RAM identity.
pub struct FileControlStream {
    budget: ControlBudget,
    socket: Option<UnixStream>,
    owned: bool,
    device: bool,
    protocol: bool,
    parked: [Option<File>; 2],
    parked_errors: [Option<File>; 2],
}
impl FileControlStream {
    /// One setup budget, from construction to releasing the negotiated socket.
    pub fn from_authorized_peer(socket: UnixStream) -> Self {
        // A shorter configured timeout tightens the whole setup, not each read.
        // If a bound cannot be inspected, do not start an unbounded operation.
        let cap = [socket.read_timeout(), socket.write_timeout()]
            .into_iter()
            .map(|r| r.map_or(Duration::ZERO, |v| v.unwrap_or(SETUP_CAP)))
            .fold(SETUP_CAP, Duration::min);
        Self::from_authorized_peer_until(socket, Instant::now() + cap)
    }
    fn from_authorized_peer_until(socket: UnixStream, deadline: Instant) -> Self {
        Self {
            budget: ControlBudget::Setup(deadline),
            socket: Some(socket),
            owned: false,
            device: false,
            protocol: false,
            parked: [None, None],
            parked_errors: [None, None],
        }
    }
    pub(crate) fn into_socket(self) -> Result<UnixStream> {
        self.budget.allowance(ControlSite::SocketRelease)?;
        self.socket
            .ok_or_else(|| invalid("closed control receiver"))
    }
    /// Answers capability queries and returns the next setup request. Any
    /// transport or protocol error permanently closes this receiver.
    pub fn next_setup(&mut self) -> Result<Option<FileSetupMessage>> {
        let mut sock = self
            .socket
            .take()
            .ok_or_else(|| invalid("closed control receiver"))?;
        let result = self.advance(&mut sock).and_then(|next| {
            self.budget.allowance(ControlSite::Delivery)?;
            Ok(next)
        });
        if matches!(result, Ok(Some(_))) {
            self.socket = Some(sock);
        } else {
            self.parked = [None, None];
            self.parked_errors = [None, None];
        }
        result
    }
    fn advance(&mut self, sock: &mut UnixStream) -> Result<Option<FileSetupMessage>> {
        loop {
            self.budget.allowance(ControlSite::NextMessage)?;
            if include!("control-ready.inc") {
                for (error, slots) in [(false, &mut self.parked), (true, &mut self.parked_errors)] {
                    for (i, slot) in slots.iter_mut().enumerate() {
                        if let Some(file) = slot.take() {
                            let index = i as u8;
                            return Ok(Some(if error {
                                FileSetupMessage::ErrorNotifier {
                                    index,
                                    file,
                                    provisional: true,
                                }
                            } else {
                                FileSetupMessage::ProvisionalCall { index, file }
                            }));
                        }
                    }
                }
            }
            let Some(Frame {
                code,
                cmd,
                body,
                file,
            }) = frame(sock, self.budget)?
            else {
                return Ok(None);
            };
            let short: [u8; 8] = body[..8].try_into().unwrap();
            let value = u64::from_ne_bytes(short);
            let fd = || file.ok_or_else(|| invalid("missing control descriptor"));
            match cmd {
                Cmd::GetFeatures => reply(sock, code, DEVICE, self.budget)?,
                Cmd::GetProtocol => reply(sock, code, PROTOCOL, self.budget)?,
                Cmd::Owner if !self.owned => self.owned = true,
                Cmd::SetFeatures if !self.device && value == DEVICE => self.device = true,
                Cmd::SetProtocol if !self.protocol && value == PROTOCOL => self.protocol = true,
                Cmd::Queues if self.protocol => reply(sock, code, 2, self.budget)?,
                _ if include!("preboot-park.inc") => {
                    if value > 1 {
                        return Err(invalid("invalid preboot notifier index"));
                    }
                    let slots = if matches!(cmd, Cmd::ErrFd) {
                        &mut self.parked_errors
                    } else {
                        &mut self.parked
                    };
                    let slot = &mut slots[value as usize];
                    if include!("preboot-reject.inc") {
                        return Err(invalid("duplicate preboot error notifier"));
                    }
                    *slot = Some(fd()?);
                }
                _ if !(include!("control-ready.inc")) => {
                    return Err(invalid("incomplete virtiofs negotiation"))
                }
                _ => {
                    return Ok(Some(match cmd {
                        Cmd::Memory => FileSetupMessage::Memory { body, file: fd()? },
                        Cmd::Num => FileSetupMessage::Num(short),
                        Cmd::Addr => FileSetupMessage::Addr(body),
                        Cmd::Base => FileSetupMessage::Base(short),
                        Cmd::Kick | Cmd::Call | Cmd::ErrFd => {
                            if value > 1 {
                                return Err(invalid("unsupported event queue index or NOFD"));
                            }
                            let index = value as u8;
                            let file = fd()?;
                            if matches!(cmd, Cmd::Kick) {
                                FileSetupMessage::Kick { index, file }
                            } else if matches!(cmd, Cmd::ErrFd) {
                                FileSetupMessage::ErrorNotifier {
                                    index,
                                    file,
                                    provisional: false,
                                }
                            } else {
                                FileSetupMessage::Call { index, file }
                            }
                        }
                        Cmd::Enable => {
                            let i = u32::from_ne_bytes(short[..4].try_into().unwrap());
                            let e = u32::from_ne_bytes(short[4..].try_into().unwrap());
                            if i > 1 || e > 1 {
                                return Err(invalid("invalid queue enable"));
                            }
                            FileSetupMessage::Enable {
                                index: i as u8,
                                enabled: e == 1,
                            }
                        }
                        _ => return Err(invalid("invalid or repeated control negotiation")),
                    }))
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "file_control_tests.rs"]
pub(crate) mod tests;
