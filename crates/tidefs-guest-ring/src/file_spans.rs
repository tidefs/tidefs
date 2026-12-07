// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

pub(super) struct Chain {
    // Input header, input argument, output header, in descriptor order.
    pub prefix: [Range<usize>; 3],
    pub payload: Vec<Range<usize>>,
    pub payload_len: usize,
    pub body: Vec<Range<usize>>,
    pub capacity: usize,
}

pub(super) enum Frame {
    WithArgument(Chain),
    HeaderOnly {
        header: Range<usize>,
        reply: Range<usize>,
    },
}

/// Snapshot every direct extent, including segments beyond the eventual EOF.
/// No request handler or guest store runs before the last descriptor passes.
pub(super) fn spans(
    b: &Bound,
    mut i: u16,
    peer: &[Range<usize>],
    arg_len: std::ops::RangeInclusive<usize>,
) -> Result<Frame> {
    let mut prefix: [Range<usize>; 3] = std::array::from_fn(|_| 0..0);
    let mut body = Vec::new();
    let mut payload = Vec::new();
    let mut payload_len: usize = 0;
    let mut seen = 0u128;
    let mut total = 0usize;
    let mut part = 0;
    loop {
        if i >= b.layout.slots || seen & (1u128 << i) != 0 {
            return Err(invalid("invalid ordinary descriptor chain"));
        }
        seen |= 1u128 << i;
        let mut d = [0; 16];
        b.mem
            .as_volatile_slice()
            .read_slice(&mut d, b.layout.desc + usize::from(i) * 16)
            .map_err(io::Error::other)?;
        let len = u32::from_le_bytes(d[8..12].try_into().unwrap()) as usize;
        let flags = u16::from_le_bytes(d[12..14].try_into().unwrap());
        let short = include!("destroy-tail.inc");
        // A no-argument request with a body reply skips the input slot. Keep
        // the range empty so dispatch must explicitly accept input length 0.
        let skip_arg = include!("statfs-tail.inc");
        // Only a 40-byte WRITE argument may have further device-readable
        // extents. Keep them separate from the reply, including alias checks.
        let data = part == 2
            && prefix[1].len() == 40
            && flags == 1
            && len > 0
            && payload.len() < MAX_DATA_SEGMENTS as usize
            && payload_len.saturating_add(len) <= 4096;
        let valid = data
            || short
            || skip_arg
            || match part {
                0 => flags == 1 && len == 40,
                1 => flags == 1 && arg_len.contains(&len),
                2 => matches!(flags, 2 | 3) && len == 16,
                _ => {
                    let count = body.len();
                    matches!(flags, 2 | 3) && (include!("scatter-admit.inc"))
                }
            };
        if !valid {
            return Err(invalid("unsupported ordinary descriptor shape"));
        }
        let off = u64::from_le_bytes(d[..8].try_into().unwrap())
            .checked_sub(b.guest_base)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid("unmapped ordinary extent"))?;
        let r = extent(off, len, b.mem.size())?;
        if b.tables
            .iter()
            .chain(peer)
            .chain(&prefix[..part.min(3)])
            .chain(&payload)
            .chain(&body)
            .any(|prev| overlaps(prev, &r))
        {
            return Err(invalid("ordinary extents overlap"));
        }
        if data {
            payload_len += len;
            payload.push(r);
            i = u16::from_le_bytes(d[14..].try_into().unwrap());
            continue;
        }
        if short {
            return Ok(Frame::HeaderOnly {
                header: prefix[0].clone(),
                reply: r,
            });
        }
        if skip_arg {
            part = 2;
        }
        if part < 3 {
            prefix[part] = r;
        } else {
            total += len;
            body.push(r);
        }
        if flags == 2 {
            return Ok(Frame::WithArgument(Chain {
                prefix,
                payload,
                payload_len,
                body,
                capacity: total,
            }));
        }
        part += 1;
        i = u16::from_le_bytes(d[14..].try_into().unwrap());
    }
}
