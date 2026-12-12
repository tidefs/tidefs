// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{visit, worker::FileWorker, *};

// One Linux FUSE packet including its header and control arguments. The
// ring depth independently bounds the number of descriptor snapshots.
const MAX_FRAME: usize = 128 * 1024 + 4096;

pub(crate) struct FramedFileExport<F> {
    dispatch: F,
    live: Option<(MmapRegion<()>, ())>,
    guest_base: u64,
    requests: FileRing,
    hiprio: FileRing,
    destroyed: bool,
}

impl<F: FnMut(&[u8], bool, usize) -> Result<Vec<u8>>> FramedFileExport<F> {
    pub(crate) fn new(memory: FileQueueMemory, dispatch: F) -> Self {
        Self {
            dispatch,
            live: Some((memory.map, ())),
            guest_base: memory.guest_base,
            requests: memory.requests,
            hiprio: memory.hiprio,
            destroyed: false,
        }
    }

    pub(crate) fn run_on_control(
        self,
        hiprio: WorkerLane,
        requests: WorkerLane,
        socket: &std::os::unix::net::UnixStream,
        stop: &std::fs::File,
    ) -> Result<FileQueueBases> {
        self.drive(
            hiprio,
            requests,
            super::worker::Source::Control(socket),
            Some(stop),
        )
    }

    fn step(&mut self, forget: bool) -> Result<u16> {
        let (ring, peer) = if forget {
            (&mut self.hiprio, &self.requests)
        } else {
            (&mut self.requests, &self.hiprio)
        };
        let dispatch = &mut self.dispatch;
        let destroyed = &mut self.destroyed;
        visit(
            &mut self.live,
            self.guest_base,
            ring,
            &peer.tables,
            |b, head, (), peer| {
                let end = exchange(b, head, peer, forget, dispatch)?;
                *destroyed |= end;
                Ok(())
            },
        )
    }
}

impl<F: FnMut(&[u8], bool, usize) -> Result<Vec<u8>>> FileWorker for FramedFileExport<F> {
    fn live_memory(&self) -> Result<&MmapRegion<()>> {
        self.live
            .as_ref()
            .map(|(m, _)| m)
            .ok_or_else(lookup::closed)
    }

    fn rings(&self) -> [&FileRing; 2] {
        [&self.hiprio, &self.requests]
    }

    fn step_forget(&mut self) -> Result<u16> {
        self.step(true)
    }

    fn step_lookup(&mut self) -> Result<u16> {
        self.step(false)
    }

    fn destroyed(&self) -> bool {
        self.destroyed
    }

    fn needs_clean_detach(&self) -> bool {
        true
    }
}

fn exchange(
    b: &Bound,
    head: u16,
    peer: &[Range<usize>],
    forget: bool,
    dispatch: &mut impl FnMut(&[u8], bool, usize) -> Result<Vec<u8>>,
) -> Result<bool> {
    let mut input = Vec::<Range<usize>>::new();
    let mut output = Vec::<Range<usize>>::new();
    let mut seen = 0u128;
    let mut n = head;
    let mut read = 0usize;
    let mut cap = 0usize;
    let mem = b.mem.as_volatile_slice();
    loop {
        if n >= b.layout.slots || seen & (1u128 << n) != 0 {
            return Err(invalid("guest FUSE chain repeats a descriptor"));
        }
        seen |= 1u128 << n;
        let mut d = [0; 16];
        mem.read_slice(&mut d, b.layout.desc + usize::from(n) * 16)
            .map_err(io::Error::other)?;
        let len = u32::from_le_bytes(d[8..12].try_into().unwrap()) as usize;
        let flags = u16::from_le_bytes(d[12..14].try_into().unwrap());
        let write = flags & 2 != 0;
        if flags & !3 != 0 || len == 0 || write && forget || !write && !output.is_empty() {
            return Err(invalid(
                "guest FUSE chain has an unsupported direction or descriptor",
            ));
        }
        let off = u64::from_le_bytes(d[..8].try_into().unwrap())
            .checked_sub(b.guest_base)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid("unmapped guest FUSE descriptor"))?;
        let range = extent(off, len, b.mem.size())?;
        if input
            .iter()
            .chain(&output)
            .chain(&b.tables)
            .chain(peer)
            .any(|p| overlaps(p, &range))
        {
            return Err(invalid("guest FUSE descriptor aliases a validated range"));
        }
        let (total, spans) = if write {
            (&mut cap, &mut output)
        } else {
            (&mut read, &mut input)
        };
        *total = total
            .checked_add(len)
            .filter(|n| *n <= MAX_FRAME)
            .ok_or_else(|| invalid("guest FUSE packet exceeds the bound"))?;
        spans.push(range);
        if flags & 1 == 0 {
            break;
        }
        n = u16::from_le_bytes(d[14..16].try_into().unwrap());
    }
    if read < 40 || !forget && cap < 16 {
        return Err(invalid("guest FUSE header space missing"));
    }
    let mut request = vec![0; read];
    let mut at = 0;
    for r in input {
        mem.read_slice(&mut request[at..at + r.len()], r.start)
            .map_err(io::Error::other)?;
        at += r.len();
    }
    let reply = dispatch(&request, forget, cap)?;
    let written = reply.len();
    if forget && written != 0 || !forget && !(16..=cap).contains(&written) {
        return Err(invalid(
            "guest FUSE completion does not fit its saved spans",
        ));
    }
    let mut rest = reply.as_slice();
    for r in output {
        if rest.is_empty() {
            break;
        }
        let (data, remaining) = rest.split_at(rest.len().min(r.len()));
        mem.write_slice(data, r.start).map_err(io::Error::other)?;
        rest = remaining;
    }
    let used = UsedElement { b, head };
    used.element(written as u32)?;
    used.release()?;
    // FUSE_DESTROY (38) with a successful FUSE out header.
    Ok(!forget && request[4..8] == 38u32.to_le_bytes() && reply[4..8] == [0; 4])
}
