// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Bounded transport for immutable codec inputs and results. No member fd.
use super::checkpoint_service_probe::{invalid, receive, send, serve_bounded, Reservation};
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, memfd_create, MemfdFlags, SealFlags};
use rustix::net::RecvFlags;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::FileExt;
use std::path::Path;

#[path = "foreground_write_service_probe/profile.rs"]
pub mod profile;
use profile::{measure, Stage};

pub const WRITE_BYTES: usize = 128 << 10;
const REQUEST: usize = 31;
const SEALED: SealFlags = SealFlags::WRITE
    .union(SealFlags::GROW)
    .union(SealFlags::SHRINK)
    .union(SealFlags::SEAL);

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum WriteProbe {
    Run,
    Hold,
    Damage,
    HoldAfterReplyLoss,
}

#[derive(Clone, Copy)]
pub struct Codec {
    pub algorithm: u16,
    pub level: i32,
    pub min_savings: u64,
}

fn sealed(bytes: &[u8]) -> io::Result<File> {
    let mut image = File::from(memfd_create(
        "tidefs-write-input",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    image.write_all(bytes)?;
    fcntl_add_seals(&image, SEALED)?;
    Ok(image)
}

fn read_sealed(file: File, max: usize) -> io::Result<Vec<u8>> {
    let len = file.metadata()?.len();
    if !(1..=max as u64).contains(&len) || !fcntl_get_seals(&file)?.contains(SEALED) {
        return Err(invalid(
            "write service image is unsealed or exceeds its grant",
        ));
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(bytes)
}

pub struct WriteInFlight {
    reservation: Reservation,
    request: [u8; REQUEST],
}

impl WriteInFlight {
    pub fn submit(
        reservation: Reservation,
        bytes: &[u8],
        codec: Codec,
        mode: WriteProbe,
    ) -> io::Result<Self> {
        let request = write_packet(reservation.0.as_fd(), bytes, codec, mode)?;
        Ok(Self {
            reservation,
            request,
        })
    }

    pub fn completion_fd(&self) -> BorrowedFd<'_> {
        self.reservation.0.as_fd()
    }

    pub fn collect(&mut self) -> io::Result<Vec<u8>> {
        let (reply, mut files) = receive::<REQUEST>(self.completion_fd(), 1, RecvFlags::DONTWAIT)?;
        if reply != self.request {
            return Err(invalid("foreign prepared write"));
        }
        read_sealed(File::from(files.pop().unwrap()), WRITE_BYTES + 2)
    }
}

fn write_packet(
    peer: BorrowedFd<'_>,
    bytes: &[u8],
    codec: Codec,
    mode: WriteProbe,
) -> io::Result<[u8; REQUEST]> {
    if bytes.len() != WRITE_BYTES {
        return Err(invalid("write service requires one exact chunk"));
    }
    let mut request = [0; REQUEST];
    request[0] = mode as u8;
    request[1..17].copy_from_slice(&rand::random::<[u8; 16]>());
    request[17..19].copy_from_slice(&codec.algorithm.to_le_bytes());
    request[19..23].copy_from_slice(&codec.level.to_le_bytes());
    request[23..31].copy_from_slice(&codec.min_savings.to_le_bytes());
    let image = measure(Stage::SealInput, || sealed(bytes))?;
    measure(Stage::SendInput, || send(peer, &request, &[image.as_fd()]))?;
    Ok(request)
}

fn prepare_image(
    peer: BorrowedFd<'_>,
    request: [u8; REQUEST],
    input: File,
    hold: &impl Fn(&[u8]) -> io::Result<()>,
    prepare: &impl Fn(Codec, &[u8]) -> io::Result<Vec<u8>>,
) -> io::Result<Option<File>> {
    let bytes = measure(Stage::WorkerRead, || read_sealed(input, WRITE_BYTES))?;
    if bytes.len() != WRITE_BYTES || request[0] > WriteProbe::HoldAfterReplyLoss as u8 {
        return Err(invalid("invalid write request"));
    }
    if request[0] == WriteProbe::HoldAfterReplyLoss as u8 {
        rustix::net::shutdown(peer, rustix::net::Shutdown::Write)?;
        // EOF at the client cannot reclaim a slot held by this worker.
        hold(&bytes)?;
        return Ok(None);
    }
    if request[0] == WriteProbe::Hold as u8 {
        hold(&bytes)?;
    }
    let codec = Codec {
        algorithm: u16::from_le_bytes(request[17..19].try_into().unwrap()),
        level: i32::from_le_bytes(request[19..23].try_into().unwrap()),
        min_savings: u64::from_le_bytes(request[23..31].try_into().unwrap()),
    };
    let mut encoded = measure(Stage::Codec, || prepare(codec, &bytes))?;
    if !(3..=WRITE_BYTES + 2).contains(&encoded.len()) {
        return Err(invalid("oversize encoded write"));
    }
    if request[0] == WriteProbe::Damage as u8 {
        encoded[2] ^= 1;
    }
    measure(Stage::SealOutput, || sealed(&encoded)).map(Some)
}

pub fn serve_writes(
    path: &Path,
    clients: usize,
    hold: impl Fn(&[u8]) -> io::Result<()> + Sync,
    prepare: impl Fn(Codec, &[u8]) -> io::Result<Vec<u8>> + Sync,
) -> io::Result<()> {
    serve_bounded(path, clients, |peer, slot| {
        let (request, mut files) = receive::<REQUEST>(peer.as_fd(), 1, RecvFlags::empty())?;
        let input = File::from(files.pop().unwrap());
        let output = prepare_image(peer.as_fd(), request, input, &hold, &prepare)?;
        drop(slot);
        if let Some(output) = output {
            send(peer.as_fd(), &request, &[output.as_fd()])?;
        }
        Ok(())
    })
}

#[path = "foreground_write_service_probe/session.rs"]
mod session;
pub use session::{
    serve_profiled_write_sessions, serve_write_sessions, WriteSession, WriteSessionJob,
};
