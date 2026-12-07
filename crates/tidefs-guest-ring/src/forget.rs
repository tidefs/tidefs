// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

use super::lookup::{closed, Ledger};

struct Forget {
    node: u64,
    nlookup: u64,
}

/// A synchronous hiprio queue with exclusive access to one attachment's ledger.
pub struct ForgetBinding<'q> {
    queue: Binding<'q>,
    credits: Ledger,
}

impl LookupSession {
    /// Bind an authorized hiprio mapping. No other queue's tables may alias this region.
    /// A rejected layout leaves the session untouched. Once bound, only a successful
    /// stop and a successful callback return make the ledger available for rebind.
    pub fn with_forget_mapping<R>(
        &mut self,
        map: MmapRegion<()>,
        layout: Layout,
        guest_base: u64,
        base: u16,
        run: impl for<'q> FnOnce(&mut ForgetBinding<'q>) -> Result<R>,
    ) -> Result<R> {
        with_mapping(map, layout, guest_base, base, |queue| {
            // Fail closed on early return or unwind without depending on Drop.
            let credits = self.0.take().ok_or_else(closed)?;
            let mut ring = ForgetBinding { queue, credits };
            let result = run(&mut ring)?;
            if ring.queue.bound.is_some() {
                return Err(invalid("forget queue left without a clean stop"));
            }
            self.0 = Some(ring.credits);
            Ok(result)
        })?
    }
}
impl ForgetBinding<'_> {
    /// Account for an ordinary lookup processed by this same synchronous owner.
    pub fn grant_lookup(&mut self, id: u64) -> Result<()> {
        if self.queue.fenced {
            return Err(invalid("forget queue not live"));
        }
        self.credits.grant(id)
    }

    pub fn serve_one(&mut self) -> Result<bool> {
        let credits = &mut self.credits;
        self.queue
            .with_head(|b, head| apply_one(b, head, credits, &[]))
    }

    pub fn stop(&mut self) -> Result<u16> {
        self.queue.stop()
    }
}
pub(super) fn apply_one(
    b: &Bound,
    head: u16,
    credits: &mut Ledger,
    peer: &[Range<usize>],
) -> Result<()> {
    let request = read_forget(b, head, peer)?;
    let used = UsedElement { b, head };
    let mut apply = |q: Forget| credits.forget(q.node, q.nlookup);
    include!("forget-completion.inc")
}
fn read_forget(b: &Bound, head: u16, peer: &[Range<usize>]) -> Result<Forget> {
    let mut d = [0u8; 16];
    let mem = b.mem.as_volatile_slice();
    mem.read_slice(&mut d, b.layout.desc + 16 * usize::from(head))
        .map_err(io::Error::other)?;
    let flags = u16::from_le_bytes(d[12..14].try_into().unwrap());
    let desc_len = u32::from_le_bytes(d[8..12].try_into().unwrap());
    if !include!("forget-desc.inc") {
        return Err(invalid("expected one readable 48-byte FORGET descriptor"));
    }
    let addr = u64::from_le_bytes(d[..8].try_into().unwrap());
    let start = addr
        .checked_sub(b.guest_base)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| invalid("unmapped FORGET"))?;
    let r = extent(start, 48, b.mem.size())?;
    if b.tables.iter().chain(peer).any(|t| overlaps(t, &r)) {
        return Err(invalid("FORGET aliases queue metadata"));
    }
    let mut raw = [0; 48];
    mem.read_slice(&mut raw, start).map_err(io::Error::other)?;
    let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().unwrap());
    let wide = |i: usize| u64::from_le_bytes(raw[i..i + 8].try_into().unwrap());
    let request = Forget {
        node: wide(16),
        nlookup: wide(40),
    };
    // Bytes 36..38 specify total_extlen in the extended FUSE header. No
    // extension is negotiated; do not treat unrelated padding as authority.
    let wire_len = word(0);
    let opcode = word(4);
    let extlen = u16::from_le_bytes(raw[36..38].try_into().unwrap());
    if !include!("forget-body.inc") {
        return Err(invalid("invalid single FORGET"));
    }
    Ok(request)
}
