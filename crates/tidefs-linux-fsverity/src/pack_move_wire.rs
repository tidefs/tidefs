// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Fixed V1 little-endian records shared by the native disk and its Linux client.
pub const STATUS: u32 = 0x8048_7f20;
pub const SUBMIT: u32 = 0x4028_7f21;
const MAGIC: &[u8; 8] = b"TFSPMOV1";

pub struct Status {
    pub instance: [u8; 16],
    pub epoch: u64,
    pub inode: u64,
    pub publishes: u64,
    pub last_error: i32,
    pub busy: bool,
    pub sectors: u64,
    pub device: u64,
}
impl Status {
    pub fn encode(&self) -> [u8; 72] {
        let mut b = [0; 72];
        b[..8].copy_from_slice(MAGIC);
        b[8..24].copy_from_slice(&self.instance);
        b[24..32].copy_from_slice(&self.epoch.to_le_bytes());
        b[32..40].copy_from_slice(&self.inode.to_le_bytes());
        b[40..48].copy_from_slice(&self.publishes.to_le_bytes());
        b[48..52].copy_from_slice(&self.last_error.to_le_bytes());
        b[52] = u8::from(self.busy);
        b[56..64].copy_from_slice(&self.sectors.to_le_bytes());
        b[64..72].copy_from_slice(&self.device.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8; 72]) -> Option<Self> {
        if &b[..8] != MAGIC || b[52] > 1 || b[53..56] != [0; 3] {
            return None;
        }
        let word = |start| u64::from_le_bytes(b[start..start + 8].try_into().unwrap());
        Some(Self {
            instance: b[8..24].try_into().ok()?,
            epoch: word(24),
            inode: word(32),
            publishes: word(40),
            last_error: i32::from_le_bytes(b[48..52].try_into().ok()?),
            busy: b[52] != 0,
            sectors: word(56),
            device: word(64),
        })
    }
}
pub struct Request {
    pub instance: [u8; 16],
    pub epoch: u64,
    pub fd: u32,
}
impl Request {
    pub fn encode(&self) -> [u8; 40] {
        let mut b = [0; 40];
        b[..8].copy_from_slice(MAGIC);
        b[8..24].copy_from_slice(&self.instance);
        b[24..32].copy_from_slice(&self.epoch.to_le_bytes());
        b[32..36].copy_from_slice(&self.fd.to_le_bytes());
        b
    }
    pub fn decode(b: &[u8; 40]) -> Option<Self> {
        if &b[..8] != MAGIC || b[36..] != [0; 4] {
            return None;
        }
        Some(Self {
            instance: b[8..24].try_into().ok()?,
            epoch: u64::from_le_bytes(b[24..32].try_into().ok()?),
            fd: u32::from_le_bytes(b[32..36].try_into().ok()?),
        })
    }
}
