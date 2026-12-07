// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

enum Kind {
    Accept,
    Propose,
    Decline,
}

/// Extended Linux INIT only. Negotiate the one-page request limit when offered;
/// ignore every capability that would change the supported operations.
pub(super) fn serve(b: &Bound, head: u16, peer: &[Range<usize>]) -> Result<bool> {
    let Frame::WithArgument(chain) = spans(b, head, peer, 64..=64)? else {
        return Err(invalid("INIT requires an argument"));
    };
    let [hdr, input, reply] = &chain.prefix;
    if input.len() != 64 || chain.body.len() != 1 || chain.capacity != 64 {
        return Err(invalid("invalid INIT argument or reply capacity"));
    }
    let mem = b.mem.as_volatile_slice();
    let mut h = [0; 40];
    let mut payload = [0; 64];
    mem.read_slice(&mut h, hdr.start)
        .map_err(io::Error::other)?;
    let unique = u64::from_le_bytes(h[8..16].try_into().unwrap());
    if u32::from_le_bytes(h[..4].try_into().unwrap()) != 104
        || u32::from_le_bytes(h[4..8].try_into().unwrap()) != 26
        || unique == 0
        || unique >> 63 != 0
        || h[16..24] != [0; 8]
        || h[36..38] != [0; 2]
    {
        return Err(invalid("expected INIT for pending attachment"));
    }
    mem.read_slice(&mut payload, input.start)
        .map_err(io::Error::other)?;
    let major = u32::from_le_bytes(payload[..4].try_into().unwrap());
    let minor = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    let kind = include!("init-kind.inc");
    let mut body = [0; 64];
    body[..4].copy_from_slice(&7u32.to_le_bytes());
    let negotiated = include!("init-minor.inc");
    body[4..8].copy_from_slice(&negotiated.to_le_bytes());
    body[20..24].copy_from_slice(&4096u32.to_le_bytes());
    body[24..28].copy_from_slice(&1u32.to_le_bytes());
    let out = Output {
        mem: &b.mem,
        unique,
        header_at: reply.start,
        body_ranges: &chain.body,
        capacity: chain.capacity,
    };
    let used = UsedElement { b, head };
    match kind {
        Kind::Accept => {
            let offered_flags = u32::from_le_bytes(payload[12..16].try_into().unwrap());
            include!("init-pages.inc");
            let errno = 0;
            include!("init-accept.inc")
        }
        Kind::Propose => {
            let errno = 0;
            include!("init-propose.inc")
        }
        Kind::Decline => {
            let errno = 71;
            include!("init-decline.inc")
        }
    }
}
