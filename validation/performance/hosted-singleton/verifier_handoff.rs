// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Disposable lower-bound probe: pass one sealed anonymous file to a child.
//! No Pool, admission, live transport, or FUSE code is exercised here.
#![forbid(unsafe_code)]

use std::fs::File;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags};
use rustix::net::{recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags,
    ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
use tidefs_linux_fsverity::SealedReadMap;

const UNIT: usize = 128 << 10;
const OFFSET: usize = 44 + 128;
const BYTES: usize = OFFSET + UNIT + 96;
const BODY: usize = 5 * 8;
const REPLY: usize = BODY + 32;
const TRIALS: usize = 512;
const LIMIT: Duration = Duration::from_secs(2);

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "verifier probe: invalid handoff")
}

fn sealed_file(seal: bool) -> io::Result<File> {
    let mut file: File = memfd_create("qa-read-verifier", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?.into();
    let mut bytes = vec![0; BYTES];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = (i.wrapping_mul(47) ^ (i >> 8)) as u8;
    }
    file.write_all(&bytes)?;
    if seal {
        fcntl_add_seals(&file, SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL)?;
    }
    Ok(file)
}

fn request(id: u64, file: &File, offset: usize) -> io::Result<[u8; BODY]> {
    let meta = file.metadata()?;
    let mut wire = [0; BODY];
    for (dst, value) in wire.chunks_exact_mut(8).zip([id, meta.dev(), meta.ino(), BYTES as u64, offset as u64]) {
        dst.copy_from_slice(&value.to_le_bytes());
    }
    Ok(wire)
}

fn send(stream: &UnixStream, file: &File, body: &[u8; BODY]) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let rights = [file.as_fd()];
    if !ancillary.push(SendAncillaryMessage::ScmRights(&rights)) ||
        sendmsg(stream, &[IoSlice::new(body)], &mut ancillary, SendFlags::NOSIGNAL)? != BODY {
        return Err(invalid());
    }
    Ok(())
}

fn receive(stream: &mut UnixStream) -> io::Result<([u8; BODY], File)> {
    let mut wire = [0; BODY];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let rx = recvmsg(&*stream, &mut [IoSliceMut::new(&mut wire)], &mut ancillary, RecvFlags::CMSG_CLOEXEC)?;
    let mut files = ancillary.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(files) => Some(files),
        _ => None,
    }).flatten();
    let file = files.next().ok_or_else(invalid)?;
    if files.next().is_some() || rx.bytes == 0 || rx.flags.intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC) {
        return Err(invalid());
    }
    stream.read_exact(&mut wire[rx.bytes..])?;
    Ok((wire, File::from(file)))
}

fn hash(file: &File) -> io::Result<blake3::Hash> {
    let map = SealedReadMap::new(file, BYTES)?;
    Ok(blake3::hash(&map.as_slice()[OFFSET..OFFSET + UNIT]))
}

fn verify(wire: &[u8; BODY], file: &File) -> io::Result<blake3::Hash> {
    let id = u64::from_le_bytes(wire[..8].try_into().unwrap());
    if *wire != request(id, file, OFFSET)? { return Err(invalid()); }
    hash(file)
}

fn collect(wire: &[u8; BODY], expected: blake3::Hash, reply: &[u8; REPLY]) -> io::Result<()> {
    if reply[..BODY] != *wire || reply[BODY..] != *expected.as_bytes() { return Err(invalid()); }
    Ok(())
}

fn child(socket: &Path) -> io::Result<()> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(LIMIT))?;
    stream.set_write_timeout(Some(LIMIT))?;
    // Fixed number of operations so a broken test cannot retain a worker.
    for _ in 0..TRIALS + 3 {
        let (body, file) = receive(&mut stream)?;
        let mut reply = [0; REPLY];
        if let Ok(digest) = verify(&body, &file) {
            reply[..BODY].copy_from_slice(&body);
            reply[BODY..].copy_from_slice(digest.as_bytes());
        }
        drop(file);
        stream.write_all(&reply)?;
    }
    Ok(())
}

fn owner(listener: UnixListener, pid: u32) -> io::Result<()> {
    let (mut stream, _) = listener.accept()?;
    if rustix::net::sockopt::socket_peercred(&stream)?.pid.as_raw_nonzero().get() as u32 != pid {
        return Err(invalid());
    }
    stream.set_read_timeout(Some(LIMIT))?;
    stream.set_write_timeout(Some(LIMIT))?;
    let mut reply = [0; REPLY];
    let good = sealed_file(true)?;
    let digest = hash(&good)?;
    let bad = sealed_file(false)?;
    for (file, body) in [(&bad, request(1, &bad, OFFSET)?),
                        (&good, request(2, &good, OFFSET + 1)?),
                        (&good, request(3, &bad, OFFSET)?)] {
        send(&stream, file, &body)?;
        stream.read_exact(&mut reply)?;
        if reply != [0; REPLY] || collect(&body, digest, &reply).is_ok() { return Err(invalid()); }
    }
    for id in 4..TRIALS as u64 + 4 {
        // Pre-create file and body on both arms. Every trial hashes the same
        // bytes using a fresh mapping; alternate the two arm orders.
        let file = sealed_file(true)?;
        let body = request(id, &file, OFFSET)?;
        let inline = || -> io::Result<u128> {
            let start = Instant::now();
            if hash(&file)? != digest { return Err(invalid()); }
            Ok(start.elapsed().as_nanos())
        };
        let mut peer = || -> io::Result<(u128, u128)> {
            let start = Instant::now();
            send(&stream, &file, &body)?;
            let sent = start.elapsed().as_nanos();
            stream.read_exact(&mut reply)?;
            collect(&body, digest, &reply)?;
            Ok((sent, start.elapsed().as_nanos()))
        };
        let (local, (sent, remote)) = if id % 2 == 0 { (inline()?, peer()?) } else {
            let remote = peer()?;
            (inline()?, remote)
        };
        if id == 4 {
            let old = request(id - 1, &file, OFFSET)?;
            let bad_digest = blake3::hash(b"different content");
            if collect(&old, digest, &reply).is_ok() || collect(&body, bad_digest, &reply).is_ok() {
                return Err(invalid());
            }
        }
        println!("{id} {local} {sent} {remote}");
    }
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    match args.as_slice() {
        [_, mode, socket] if mode == "--child" => child(Path::new(socket)),
        [_, socket] => {
            let listener = UnixListener::bind(socket)?;
            let mut worker = std::process::Command::new(std::env::current_exe()?).arg("--child").arg(socket).spawn()?;
            let result = owner(listener, worker.id());
            if result.is_err() { let _ = worker.kill(); }
            let status = worker.wait()?;
            result?;
            if !status.success() { return Err(invalid()); }
            eprintln!("512 exact digests; unsealed, wrong range, substituted object, stale ID and mismatched digest refused");
            Ok(())
        }
        _ => Err(invalid()),
    }
}
