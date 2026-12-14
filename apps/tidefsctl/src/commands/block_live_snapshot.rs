// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Fixed-size snapshot request on the existing authenticated local endpoint.
//! No device path or volume ID is accepted: the socket is bound to one writer.
use super::*;
use std::num::NonZeroU64;
use tidefs_local_member::RootStamp;
pub(super) const MAGIC: &[u8; 8] = b"TFSCAP01";
pub(super) const REQUEST_SIZE: usize = 48;
const SIZE: usize = 88;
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
pub(in super::super) fn client(a: Args) -> io::Result<()> {
    let socket = SocketName::open(&a.socket)?;
    let mut s = UnixStream::connect(&socket.path)?;
    peer(&s)?;
    let mut q = [0; REQUEST_SIZE];
    q[..8].copy_from_slice(MAGIC);
    q[8..24].copy_from_slice(&a.instance);
    q[24..32].copy_from_slice(&a.expected_generation.get().to_le_bytes());
    q[32..48].copy_from_slice(&a.snapshot);
    s.set_write_timeout(Some(TIMEOUT))?;
    s.write_all(&q)?;
    s.shutdown(Shutdown::Write)?;
    let b = record::<SIZE>(&s, CAPTURE_REPLY_TIMEOUT)
        .map_err(|_| bad("snapshot result unknown; inspect the member before retrying"))?;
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
