// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

/// Private request bytes, not a view of live descriptors or guest memory.
pub struct Request {
    pub kind: u32,
    pub sector: u64,
    pub input: Vec<u8>,
    pub output_len: usize,
}
/// Success must fill all writable data descriptors. Errors write only status.
pub enum Reply {
    Ok(Vec<u8>),
    IoError,
    Unsupported,
}

enum Role {
    Header,
    InputData,
    OutputData,
    Status,
}
fn role(first: bool, more: bool, writable: bool, len: usize) -> Option<Role> {
    include!("descriptor.inc")
}
struct Grants {
    output: Vec<Range<usize>>,
    bytes: usize,
    status: usize,
}
impl Grants {
    fn complete(self, reply: Reply) -> Result<Response> {
        let mut payload = Vec::new();
        let status = match reply {
            Reply::IoError => 1,
            Reply::Unsupported => 2,
            Reply::Ok(bytes) => {
                if bytes.len() != self.bytes {
                    return Err(invalid("successful reply does not fit granted extents"));
                }
                let mut tail = bytes.as_slice();
                for r in self.output {
                    let (part, rest) = tail.split_at(r.len());
                    payload.push((r.start, part.to_vec()));
                    tail = rest;
                }
                0
            }
        };
        Ok(Response {
            payload,
            status_at: self.status,
            status,
        })
    }
}
impl Bound {
    pub(super) fn direct_response(
        &self,
        head: u16,
        service: impl FnOnce(Request) -> Result<Reply>,
    ) -> Result<Response> {
        // Model 'table' is the per-request observation: each visited index is
        // copied once, not assumed to be a snapshot of all guest RAM at once.
        let mut seen = 0u128;
        let mut i = head;
        let mut first = true;
        let mut occupied = self.tables.to_vec();
        let mut header = None;
        let mut input = Vec::new();
        let mut output = Vec::new();
        let mut bytes = 0usize;
        let status = loop {
            if i >= self.layout.slots || seen & (1u128 << i) != 0 {
                return Err(invalid("descriptor index or cycle"));
            }
            seen |= 1u128 << i;
            let mut raw = [0; 16];
            self.mem
                .as_volatile_slice()
                .read_slice(&mut raw, self.layout.desc + 16 * usize::from(i))
                .map_err(io::Error::other)?;
            let gpa = u64::from_le_bytes(raw[..8].try_into().unwrap());
            let len = u32::from_le_bytes(raw[8..12].try_into().unwrap()) as usize;
            let flags = u16::from_le_bytes(raw[12..14].try_into().unwrap());
            let next = u16::from_le_bytes(raw[14..].try_into().unwrap());
            if flags & !3 != 0 {
                return Err(invalid("unsupported descriptor flags"));
            }
            let part = role(first, flags & 1 != 0, flags & 2 != 0, len)
                .ok_or_else(|| invalid("unsupported direct block layout"))?;
            let start = gpa
                .checked_sub(self.guest_base)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| invalid("unmapped guest address"))?;
            let r = extent(start, len, self.mem.size())?;
            if occupied.iter().any(|other| overlaps(other, &r)) {
                return Err(invalid("overlapping guest request extent"));
            }
            occupied.push(r.clone());
            match part {
                Role::Header => header = Some(r),
                Role::Status => break start,
                Role::InputData | Role::OutputData => {
                    bytes = bytes
                        .checked_add(len)
                        .filter(|n| *n <= MAX_DATA_BYTES as usize)
                        .ok_or_else(|| invalid("request data limit"))?;
                    if input.len() + output.len() >= MAX_DATA_SEGMENTS as usize {
                        return Err(invalid("request segment limit"));
                    }
                    match part {
                        Role::InputData if output.is_empty() => input.push(r),
                        Role::OutputData if input.is_empty() => output.push(r),
                        _ => return Err(invalid("mixed block data directions")),
                    }
                }
            }
            first = false;
            i = next;
        };
        let mut hdr = [0; 16];
        slice(
            &self.mem,
            &header.ok_or_else(|| invalid("missing block header"))?,
        )?
        .read_slice(&mut hdr, 0)
        .map_err(io::Error::other)?;
        let output_len = if output.is_empty() { 0 } else { bytes };
        let mut data = Vec::with_capacity(bytes - output_len);
        for r in input {
            let at = data.len();
            data.resize(at + r.len(), 0);
            slice(&self.mem, &r)?
                .read_slice(&mut data[at..], 0)
                .map_err(io::Error::other)?;
        }
        let req = Request {
            kind: u32::from_le_bytes(hdr[..4].try_into().unwrap()),
            sector: u64::from_le_bytes(hdr[8..].try_into().unwrap()),
            input: data,
            output_len,
        };
        Grants {
            output,
            bytes: output_len,
            status,
        }
        .complete(service(req)?)
    }
}
