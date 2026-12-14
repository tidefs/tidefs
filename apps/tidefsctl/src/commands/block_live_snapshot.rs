// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Fixed-size snapshot request on the existing authenticated local endpoint.
//! No device path or volume ID is accepted: the socket is bound to one writer.
use super::*;
use std::num::NonZeroU64;
use tidefs_local_member::RootStamp;
pub(super) const MAGIC: &[u8; 8] = b"TFSCAP01";
pub(super) const STATUS_MAGIC: &[u8; 8] = b"TFSOBS01";
pub(super) const REQUEST_SIZE: usize = 48;
const SIZE: usize = 88;
const STATUS_SIZE: usize = SIZE + 8;
// Capture may checkpoint pending writes, publish a new root, and verify
// readback. Only the client wait for this receipt gets the longer deadline.
const CAPTURE_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
#[derive(clap::Args, Debug)]
pub struct Args {
    /// Source-scoped snapshot ID (32 hexadecimal digits).
    #[arg(value_parser=super::super::super::pool::canonical_id)]
    snapshot: [u8; 16],
    /// Socket of the attached canonical writer.
    #[arg(long)]
    socket: PathBuf,
    /// Instance and generation from `block reclaim status` on this socket.
    #[arg(long,value_parser=super::super::super::pool::canonical_id)]
    instance: [u8; 16],
    #[arg(long)]
    expected_generation: NonZeroU64,
    #[arg(long)]
    json: bool,
}
pub(super) fn serve(
    s: &mut UnixStream,
    q: &[u8; REQUEST_SIZE],
    token: &[u8; 16],
    control: &NodeJobControl,
) -> io::Result<()> {
    let expected = NonZeroU64::new(u64::from_le_bytes(q[24..32].try_into().unwrap()));
    let snapshot: [u8; 16] = q[32..48].try_into().unwrap();
    let mut b = [0; SIZE];
    b[..8].copy_from_slice(MAGIC);
    b[16..32].copy_from_slice(token);
    b[32..48].copy_from_slice(&snapshot);
    let same_instance = include!("capture_instance.in");
    let (code, stamp) = if !same_instance {
        (1, None)
    } else if let Some(expected) = expected {
        match control.capture(snapshot, expected) {
            Ok(st) => (0, Some(st)),
            Err(Error::MemberBusy) => (2, None),
            Err(Error::RootStampMismatch) => (3, None),
            Err(Error::NoSpace) => (4, None),
            Err(Error::SnapshotExists) => (5, None),
            Err(Error::ProfileLimit) => (6, None),
            Err(Error::SnapshotUnconfirmed { published, .. }) => (7, Some(published)),
            Err(_) => (8, None),
        }
    } else {
        (9, None)
    };
    b[8] = code;
    if let Some(RootStamp { generation, digest }) = stamp {
        b[48..56].copy_from_slice(&generation.get().to_le_bytes());
        b[56..].copy_from_slice(&digest);
    }
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(&b)?;
    s.shutdown(Shutdown::Write)
}
fn send_request(
    path: &Path,
    magic: &[u8; 8],
    instance: [u8; 16],
    generation: u64,
    snapshot: [u8; 16],
) -> io::Result<UnixStream> {
    let socket = SocketName::open(path)?;
    let mut s = UnixStream::connect(&socket.path)?;
    peer(&s)?;
    let mut q = [0; REQUEST_SIZE];
    q[..8].copy_from_slice(magic);
    q[8..24].copy_from_slice(&instance);
    q[24..32].copy_from_slice(&generation.to_le_bytes());
    q[32..48].copy_from_slice(&snapshot);
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(&q)?;
    s.shutdown(Shutdown::Write)?;
    Ok(s)
}

pub(in super::super) fn client(a: Args) -> io::Result<()> {
    let s = send_request(&a.socket, MAGIC, a.instance, a.expected_generation.get(), a.snapshot)?;
    let b = record::<SIZE>(&s, CAPTURE_REPLY_TIMEOUT)
        .map_err(|_| bad("snapshot result unknown; run `block snapshot-status` with the same snapshot ID, socket, and instance before retrying"))?;
    if &b[..8] != MAGIC || b[9..16] != [0; 7] || b[32..48] != a.snapshot {
        return Err(bad("invalid snapshot receipt"));
    }
    if b[8] == 1 {
        return Err(bad("stale attachment instance; inspect live status"));
    }
    if b[16..32] != a.instance {
        return Err(bad("snapshot receipt for another instance"));
    }
    let g = u64::from_le_bytes(b[48..56].try_into().unwrap());
    let digest = hex(&b[56..]);
    let captured = match b[8] {
        0 | 7 => {
            // The held owner can first checkpoint acknowledged writes. The
            // snapshot itself always captures its immediate predecessor.
            let expected = a.expected_generation.get();
            let captured = g
                .checked_sub(1)
                .filter(|&c| c == expected || expected.checked_add(1) == Some(c))
                .ok_or_else(|| bad("invalid snapshot publication generation"))?;
            if b[8] == 7 {
                return Err(io::Error::other(format!("published generation {g} ({digest}), but readback failed; inspect the member before retrying")));
            }
            captured
        }
        2 => return Err(bad("live writer busy; retry this command")),
        3 => return Err(bad("stale generation; inspect live status")),
        4 => {
            return Err(bad(
                "not enough space; inspect reclaim and retry explicitly",
            ))
        }
        5 => return Err(bad("snapshot already exists")),
        6 => return Err(bad("snapshot table is full")),
        _ => {
            return Err(bad(
                "snapshot refused or publication uncertain; inspect the member before retrying",
            ))
        }
    };
    let snapshot = hex(&a.snapshot);
    let instance = hex(&a.instance);
    let confirmation = format!("Snapshot {snapshot} captured generation {captured}. Published generation {g} ({digest}).");
    let delivery = (|| {
        let mut stdout = io::stdout().lock();
        if a.json {
            writeln!(
                stdout,
                "{}",
                serde_json::json!({"instance":instance,"snapshot_id":snapshot,"captured_generation":captured,"published_generation":g,"root_digest":digest})
            )?;
        } else {
            writeln!(stdout, "{confirmation}")?;
        }
        stdout.flush()
    })();
    delivery.map_err(|error| io::Error::new(error.kind(), format!(
        "failed to write live snapshot receipt to stdout: {error}; attachment instance {instance} confirmed: {confirmation} Inspect the snapshot before retrying."
    )))
}

#[derive(clap::Args, Debug)]
pub struct StatusArgs {
    /// Source-scoped snapshot ID (32 hexadecimal digits).
    #[arg(value_parser=super::super::super::pool::canonical_id)]
    snapshot: [u8; 16],
    /// The socket used for the capture.
    #[arg(long)]
    socket: PathBuf,
    /// The original attachment instance; a replacement is refused.
    #[arg(long,value_parser=super::super::super::pool::canonical_id)]
    instance: [u8; 16],
    #[arg(long)]
    json: bool,
}

pub(super) fn serve_status(
    s: &mut UnixStream,
    q: &[u8; REQUEST_SIZE],
    token: &[u8; 16],
    control: &NodeJobControl,
) -> io::Result<()> {
    let snapshot: [u8; 16] = q[32..48].try_into().unwrap();
    let mut reply = [0; STATUS_SIZE];
    reply[..8].copy_from_slice(STATUS_MAGIC);
    reply[16..32].copy_from_slice(token);
    reply[32..48].copy_from_slice(&snapshot);
    reply[8] = if &q[8..24] != token {
        1
    } else if q[24..32] != [0; 8] {
        3
    } else {
        match control.snapshot_status(snapshot) {
            Ok((stamp, captured)) => {
                reply[48..56].copy_from_slice(&stamp.generation.get().to_le_bytes());
                reply[56..88].copy_from_slice(&stamp.digest);
                reply[88..].copy_from_slice(&captured.map_or(0, NonZeroU64::get).to_le_bytes());
                0
            }
            Err(Error::MemberBusy) => 2,
            Err(_) => 4,
        }
    };
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(&reply)?;
    s.shutdown(Shutdown::Write)
}

pub(in super::super) fn status_client(a: StatusArgs) -> io::Result<()> {
    let s = send_request(&a.socket, STATUS_MAGIC, a.instance, 0, a.snapshot)?;
    let reply = record::<STATUS_SIZE>(&s, TIMEOUT)
        .map_err(|_| bad("snapshot status unavailable; no presence or absence was confirmed"))?;
    if &reply[..8] != STATUS_MAGIC || reply[9..16] != [0; 7] || reply[32..48] != a.snapshot {
        return Err(bad("invalid snapshot status reply"));
    }
    if reply[8] == 1 {
        return Err(bad("stale attachment instance; use offline snapshot inspection once the member is detached"));
    }
    if reply[16..32] != a.instance {
        return Err(bad("snapshot status reply for another instance"));
    }
    match reply[8] {
        0 => (),
        2 => return Err(bad("live writer busy; retry the status check, not the capture")),
        3 => return Err(bad("invalid snapshot status request")),
        _ => return Err(bad("owner could not verify snapshot status; inspect the member after detaching")),
    }
    let generation = u64::from_le_bytes(reply[48..56].try_into().unwrap());
    let captured = u64::from_le_bytes(reply[88..].try_into().unwrap());
    if generation == 0 || captured >= generation {
        return Err(bad("invalid snapshot status generation"));
    }
    let root_digest = hex(&reply[56..88]);
    let snapshot = hex(&a.snapshot);
    let instance = hex(&a.instance);
    let captured_generation = NonZeroU64::new(captured);
    let mut stdout = io::stdout().lock();
    let delivery = if a.json {
        writeln!(stdout, "{}", serde_json::json!({
            "instance": instance, "snapshot_id": snapshot, "present": captured_generation.is_some(),
            "captured_generation": captured_generation, "observed_generation": generation,
            "observed_root_digest": root_digest,
        }))
    } else {
        let state = match captured_generation {
            Some(captured) => format!("present (captured generation {captured})"),
            None => "absent".into(),
        };
        writeln!(stdout, "Snapshot {snapshot} is {state} on attachment {instance} at generation {generation} ({root_digest}).")
    };
    delivery.and_then(|()| stdout.flush()).map_err(|error| io::Error::new(
        error.kind(), format!("failed to write live snapshot status to stdout: {error}"),
    ))
}
