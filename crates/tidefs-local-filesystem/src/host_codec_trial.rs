// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Private experiment: one request per connection to a fixed host lane.
//! No owner, member, or dataset descriptors cross the socket.

use super::*;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

const MAX: usize = 128 << 10;
const TIME: Duration = Duration::from_millis(250);
const MAGIC: [u8; 4] = *b"TFC1";

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid private codec handoff")
}

fn checked_directory(path: &Path) -> io::Result<std::fs::Metadata> {
    let dir = std::fs::symlink_metadata(path.parent().ok_or_else(invalid)?)?;
    if !path.is_absolute() || !dir.is_dir() || dir.mode() & 0o077 != 0 {
        return Err(invalid());
    }
    Ok(dir)
}

fn timeouts(stream: &UnixStream) -> io::Result<()> {
    stream.set_read_timeout(Some(TIME))?;
    stream.set_write_timeout(Some(TIME))
}

fn submit<'a>(path: &Path, bytes: &'a [u8], policy: &ContentCompressionPolicy)
    -> io::Result<PreparedChunkPayload<'a>>
{
    let dir = checked_directory(path)?;
    let socket = std::fs::symlink_metadata(path)?;
    if !socket.file_type().is_socket() || socket.uid() != dir.uid() {
        return Err(invalid());
    }
    let stream = UnixStream::connect(path)?;
    timeouts(&stream)?;
    let mut stream = stream;
    let mut request = [0; 18];
    request[..4].copy_from_slice(&MAGIC);
    request[4..6].copy_from_slice(&policy.algorithm.as_u16().to_le_bytes());
    request[6..10].copy_from_slice(&policy.level.to_le_bytes());
    request[10..14].copy_from_slice(&(policy.min_savings_bytes as u32).to_le_bytes());
    request[14..18].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    stream.write_all(&request)?;
    stream.write_all(bytes)?;
    let mut reply = [0; 6];
    stream.read_exact(&mut reply)?;
    let algorithm = ContentCompressionAlgorithm::from_u16(u16::from_le_bytes(reply[..2].try_into().unwrap())).ok_or_else(invalid)?;
    let len = u32::from_le_bytes(reply[2..].try_into().unwrap()) as usize;
    let stored = if algorithm == ContentCompressionAlgorithm::None && len == 0 {
        Cow::Borrowed(bytes)
    } else {
        if algorithm != policy.algorithm || len == 0 || len + policy.min_savings_bytes >= bytes.len() {
            return Err(invalid());
        }
        let mut stored = vec![0; len];
        stream.read_exact(&mut stored)?;
        // Check the result against the retained input, not a worker-asserted hash.
        if decode_chunk_payload(algorithm, &stored, Some(bytes.len() as u32)).map_err(|_| invalid())? != bytes {
            return Err(invalid());
        }
        Cow::Owned(stored)
    };
    Ok(PreparedChunkPayload { algorithm, stored })
}

pub(crate) fn encode(path: &Path, record: &InodeRecord, index: u64, bytes: &[u8], policy: &ContentCompressionPolicy) -> Result<Vec<u8>> {
    if (1..=MAX).contains(&bytes.len()) && policy.min_savings_bytes < bytes.len() && policy.validate().is_ok() {
        if let Ok(prepared) = submit(path, bytes, policy) {
            return Ok(prepared.bind(record.inode_id, record.data_version, index));
        }
    }
    encode_content_chunk(record, index, bytes, policy)
}

fn serve(mut stream: UnixStream) -> io::Result<()> {
    timeouts(&stream)?;
    let mut request = [0; 18];
    stream.read_exact(&mut request)?;
    if request[..4] != MAGIC {
        return Err(invalid());
    }
    let algorithm = ContentCompressionAlgorithm::from_u16(u16::from_le_bytes(request[4..6].try_into().unwrap())).ok_or_else(invalid)?;
    let level = i32::from_le_bytes(request[6..10].try_into().unwrap());
    let min_savings_bytes = u32::from_le_bytes(request[10..14].try_into().unwrap()) as usize;
    let len = u32::from_le_bytes(request[14..18].try_into().unwrap()) as usize;
    if !matches!(algorithm, ContentCompressionAlgorithm::Zstd | ContentCompressionAlgorithm::Lz4)
        || !(1..=MAX).contains(&len) || min_savings_bytes >= len
    {
        return Err(invalid());
    }
    let policy = ContentCompressionPolicy { algorithm, level, min_savings_bytes };
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes)?;
    let payload = prepare_chunk_payload(&bytes, &policy).map_err(|_| invalid())?;
    let stored = if payload.algorithm == ContentCompressionAlgorithm::None { &[][..] } else { payload.stored.as_ref() };
    let mut reply = [0; 6];
    reply[..2].copy_from_slice(&payload.algorithm.as_u16().to_le_bytes());
    reply[2..].copy_from_slice(&(stored.len() as u32).to_le_bytes());
    stream.write_all(&reply)?;
    stream.write_all(stored)
}

/// Start the fixed private test lane. The fixture owns the socket directory.
pub fn run(path: &Path, width: usize) -> io::Result<()> {
    checked_directory(path)?;
    if !(1..=4).contains(&width) {
        return Err(invalid());
    }
    let listener = UnixListener::bind(path)?;
    std::thread::scope(|scope| {
        for _ in 1..width {
            scope.spawn(|| work(&listener));
        }
        work(&listener);
    });
    Ok(())
}

fn work(listener: &UnixListener) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => { let _ = serve(stream); }
            Err(ref error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}
