// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

/// The exact window in an independently authorized guest RAM file. Do not
/// derive these fields from an untrusted SET_MEM_TABLE message.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FileRamWindow {
    pub guest_base: u64,
    pub len: u64,
    pub file_offset: u64,
}

/// Native-endian control message *bodies*, without the vhost-user header.
/// The enclosing control session must already have checked message kinds,
/// lengths, rights, features and ownership. No IOMMU or logging in this profile.
#[derive(Copy, Clone)]
pub struct FileVringMessages<'a> {
    pub num: &'a [u8],
    pub addr: &'a [u8],
    pub base: &'a [u8],
}

fn u32_at(body: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes(body[off..off + 4].try_into().unwrap())
}
fn u64_at(body: &[u8], off: usize) -> u64 {
    u64::from_ne_bytes(body[off..off + 8].try_into().unwrap())
}
fn region(approved: FileRamWindow, body: &[u8]) -> Result<u64> {
    if body.len() != 40 || u32_at(body, 0) != 1 || u32_at(body, 4) != 0 {
        return Err(invalid("expected one vhost-user memory region"));
    }
    let advertised = FileRamWindow {
        guest_base: u64_at(body, 8),
        len: u64_at(body, 16),
        file_offset: u64_at(body, 32),
    };
    let base = u64_at(body, 24);
    if approved != advertised
        || approved.len == 0
        || approved.guest_base % 16 != 0
        || base % 16 != 0
        || [base, approved.guest_base, approved.file_offset]
            .iter()
            .any(|b| b.checked_add(approved.len).is_none())
    {
        return Err(invalid("unauthorized or invalid RAM window"));
    }
    Ok(base)
}
fn offset(base: u64, size: u64, addr: u64, span: u64) -> Result<usize> {
    include!("vhost-offset.inc")
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| invalid("vring table outside frontend RAM window"))
}
fn vring(base: u64, size: u64, msg: FileVringMessages<'_>) -> Result<(u32, Layout, u16)> {
    if msg.num.len() != 8 || msg.base.len() != 8 || msg.addr.len() != 40 {
        return Err(invalid("invalid vhost-user vring message length"));
    }
    let index = u32_at(msg.addr, 0);
    let q = u32_at(msg.num, 4);
    let cursor =
        u16::try_from(u32_at(msg.base, 4)).map_err(|_| invalid("invalid split queue base"))?;
    if index > 1
        || u32_at(msg.num, 0) != index
        || u32_at(msg.base, 0) != index
        || !q.is_power_of_two()
        || q > if index == 0 { 16 } else { 128 }
    {
        return Err(invalid("unsupported virtiofs vring configuration"));
    }
    // No dirty logging: never decode the unused log address as a guest or
    // frontend pointer. Reject the logging bit and all unknown flags.
    let flags = u32_at(msg.addr, 4);
    let (d, u, a) = include!("vhost-unlogged.inc")
        .ok_or_else(|| invalid("unsupported virtiofs vring address flags"))?;
    let n = u64::from(q);
    let (desc, used, avail) = include!("vhost-table-bytes.inc");
    let at = |off, span| offset(base, size, u64_at(msg.addr, off), span);
    // SET_VRING_ADDR orders the fields desc, used, avail (not split-ring order).
    Ok((
        index,
        Layout {
            slots: q as u16,
            desc: at(d, desc)?,
            used: at(u, used)?,
            avail: at(a, avail)?,
        },
        cursor,
    ))
}
struct Plan {
    size: usize,
    requests: FileRing,
    hiprio: FileRing,
}
fn plan(window: FileRamWindow, mem: &[u8], rings: [FileVringMessages<'_>; 2]) -> Result<Plan> {
    let base = region(window, mem)?;
    let a = vring(base, window.len, rings[0])?;
    let b = vring(base, window.len, rings[1])?;
    let (h, r) = match (a.0, b.0) {
        (0, 1) => (a, b),
        (1, 0) => (b, a),
        _ => return Err(invalid("expected hiprio and request queue")),
    };
    let size = usize::try_from(window.len).map_err(|_| invalid("unrepresentable region length"))?;
    let (requests, hiprio) = file_rings(
        size,
        r.1,
        h.1,
        FileQueueBases {
            requests: r.2,
            hiprio: h.2,
        },
    )?;
    Ok(Plan {
        size,
        requests,
        hiprio,
    })
}

#[cfg(target_os = "linux")]
impl FileQueueMemory {
    /// Bind one owned, previously authorized RAM file. This is setup only:
    /// callers must still own the control connection, events and queue enables.
    pub fn from_vhost_user_ram(
        file: std::fs::File,
        window: FileRamWindow,
        mem_table: &[u8],
        rings: [FileVringMessages<'_>; 2],
    ) -> Result<Self> {
        use rustix::fs::{fcntl_get_seals, SealFlags};
        let Plan {
            size,
            requests,
            hiprio,
        } = plan(window, mem_table, rings)?;
        let seals = fcntl_get_seals(&file)?;
        if !seals.contains(SealFlags::SHRINK | SealFlags::GROW) {
            return Err(invalid("guest RAM is not size-sealed"));
        }
        // Sample size only after the irreversible seals. Never add seals to
        // a caller's file. The mapping retains the same file description.
        if window.file_offset + window.len > file.metadata()?.len() {
            return Err(invalid("RAM window exceeds sealed backing"));
        }
        let map = MmapRegion::from_file(vm_memory::FileOffset::new(file, window.file_offset), size)
            .map_err(io::Error::other)?;
        Ok(Self {
            map,
            guest_base: window.guest_base,
            requests,
            hiprio,
        })
    }
}

#[cfg(test)]
#[path = "file_vhost_plan_tests.rs"]
mod tests;
