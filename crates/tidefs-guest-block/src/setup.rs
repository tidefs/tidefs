// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::fs::File;
use tidefs_guest_ring::{Layout, MAX_DATA_BYTES, MAX_DATA_SEGMENTS};
use vm_memory::{FileOffset, MmapRegion};
const MQ: u64 = 1;
struct Region {
    gpa: u64,
    user: u64,
    offset: u64,
    len: usize,
    file: File,
}
#[derive(Default)]
pub(super) struct Setup {
    writable: bool,
    pub(super) single_block: bool,
    owner: bool,
    pub(super) features: u64,
    protocol: u64,
    region: Option<Region>,
    pub(super) n: Option<u16>,
    addresses: Option<[u64; 3]>,
    base: Option<u16>,
    pub(super) kick: Option<File>,
    pub(super) call: Option<File>,
    pub(super) enabled: bool,
}
impl Setup {
    pub(super) fn new(writable: bool) -> Self {
        Self {
            writable,
            ..Self::default()
        }
    }
    fn required(&self) -> u64 {
        if self.writable {
            REQUIRED & !READ_ONLY
        } else {
            REQUIRED
        }
    }
    fn offered(&self) -> u64 {
        self.required() | (FEATURES & !REQUIRED)
    }
    pub(super) fn ready(&self) -> bool {
        let owner = self.owner;
        let features = self.features & self.required() == self.required();
        let protocol = self.protocol & CONFIG != 0;
        let memory = self.region.is_some();
        let size = self.n.is_some();
        let addresses = self.addresses.is_some();
        let base = self.base.is_some();
        let kick = self.kick.is_some();
        let call = self.call.is_some();
        let enabled = self.enabled;
        include!("start-rule.inc")
    }
    pub(super) fn reset_queue(&mut self) {
        self.n = None;
        self.addresses = None;
        self.base = None;
        self.kick = None;
        self.call = None;
        self.enabled = false;
    }
    pub(super) fn binding(&self) -> Result<(MmapRegion<()>, Layout, u64, u16)> {
        require(self.ready(), "incomplete binding")?;
        let r = self.region.as_ref().unwrap();
        let [d, u, a] = self.addresses.unwrap();
        let offset = |v: u64| {
            v.checked_sub(r.user)
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n < r.len)
                .ok_or_else(|| bad("unmapped vring address"))
        };
        let layout = Layout {
            slots: self.n.unwrap(),
            desc: offset(d)?,
            used: offset(u)?,
            avail: offset(a)?,
        };
        let map = MmapRegion::from_file(FileOffset::new(r.file.try_clone()?, r.offset), r.len)
            .map_err(io::Error::other)?;
        Ok((map, layout, r.gpa, self.base.unwrap()))
    }
    pub(super) fn set_enabled(&mut self, b: &[u8]) -> Result<()> {
        require(
            self.protocol & CONFIG != 0 && b.len() == 8 && u32at(b, 0) == 0 && u32at(b, 4) <= 1,
            "enable",
        )?;
        self.enabled = u32at(b, 4) != 0;
        Ok(())
    }
    pub(super) fn apply(
        &mut self,
        sock: &mut UnixStream,
        m: wire::Message,
        sectors: u64,
    ) -> Result<()> {
        let code = m.code;
        self.message(sock, m, sectors)
            .map_err(|e| io::Error::new(e.kind(), format!("vhost request {code}: {e}")))
    }
    fn message(&mut self, sock: &mut UnixStream, m: wire::Message, sectors: u64) -> Result<()> {
        let wire::Message {
            code,
            body: b,
            mut files,
        } = m;
        if !matches!(code, 5 | 12..=14) {
            require(files.is_empty(), "unexpected fds")?;
        }
        let scalar = || -> Result<u64> {
            require(b.len() == 8, "u64 payload")?;
            Ok(u64at(&b, 0))
        };
        let state = || -> Result<u32> {
            require(b.len() == 8 && u32at(&b, 0) == 0, "vring index")?;
            Ok(u32at(&b, 4))
        };
        let empty = || require(b.is_empty(), "unexpected payload");
        match code {
            1 => {
                empty()?;
                send(sock, code, &self.offered().to_le_bytes())?;
            }
            2 => {
                let f = scalar()?;
                require(f & !self.offered() == 0, "feature mismatch")?;
                self.features = f;
            }
            3 => {
                empty()?;
                require(!self.owner, "owner already set")?;
                self.owner = true;
            }
            4 => {
                empty()?;
                *self = Self {
                    single_block: self.single_block,
                    ..Self::new(self.writable)
                };
            }
            5 => {
                require(
                    self.owner
                        && files.len() == 1
                        && b.len() == 40
                        && u32at(&b, 0) == 1
                        && u32at(&b, 4) == 0,
                    "expected one fixed region",
                )?;
                let (gpa, len, user, offset) =
                    (u64at(&b, 8), u64at(&b, 16), u64at(&b, 24), u64at(&b, 32));
                let file = files.pop().unwrap();
                let meta = file.metadata()?;
                require(
                    meta.is_file()
                        && len > 0
                        && len <= 16u64 << 30
                        && offset.checked_add(len).is_some_and(|n| n <= meta.len())
                        && gpa.checked_add(len).is_some()
                        && user.checked_add(len).is_some(),
                    "invalid fixed region",
                )?;
                self.region = Some(Region {
                    gpa,
                    len: usize::try_from(len).map_err(|_| bad("region too large"))?,
                    user,
                    offset,
                    file,
                });
                self.addresses = None;
            }
            8 => {
                let n = state()?;
                require(n.is_power_of_two() && n <= 128, "queue size")?;
                self.n = Some(n as u16);
            }
            9 => {
                require(
                    b.len() == 40 && u32at(&b, 0) == 0 && u32at(&b, 4) == 0,
                    "ring addresses",
                )?;
                self.addresses = Some([u64at(&b, 8), u64at(&b, 16), u64at(&b, 24)]);
            }
            10 => {
                let n = state()?;
                self.base = Some(u16::try_from(n).map_err(|_| bad("invalid base"))?);
            }
            // No ring has been bound on the setup path. Keep the device-wide
            // negotiation and memory region, but retire this queue before ACK.
            11 => {
                require(self.owner && b == [0; 8], "unbound stop request")?;
                stop_reply(
                    || {
                        let base = self.base.ok_or_else(|| bad("unbound stop without base"))?;
                        self.reset_queue();
                        Ok(base)
                    },
                    |n| send_base(sock, n),
                )?;
            }
            12..=14 => {
                let v = scalar()?;
                require(
                    matches!(v, 0 | 256) && files.len() == usize::from(v == 0),
                    "vring fd",
                )?;
                let fd = files.pop();
                match code {
                    12 => self.kick = fd,
                    13 => self.call = fd,
                    _ => (),
                };
            }
            15 => {
                empty()?;
                send(sock, code, &(MQ | CONFIG).to_le_bytes())?;
            }
            16 => {
                let p = scalar()?;
                require(
                    p & !(MQ | CONFIG) == 0 && p & CONFIG != 0,
                    "protocol features",
                )?;
                self.protocol = p;
            }
            17 => {
                empty()?;
                require(self.protocol & MQ != 0, "no queue count negotiation")?;
                send(sock, code, &1u64.to_le_bytes())?;
            }
            18 => self.set_enabled(&b)?,
            24 => {
                require(
                    self.protocol & CONFIG != 0 && b.len() >= 12,
                    "config header",
                )?;
                let off = u32at(&b, 0) as usize;
                let n = u32at(&b, 4) as usize;
                require(
                    n > 0 && n <= 256 && b.len() == 12 + n && u32at(&b, 8) == 0,
                    "config size or flags",
                )?;
                let mut config = [0; 256];
                config[..8].copy_from_slice(&sectors.to_le_bytes());
                let (size, segs) = if self.single_block {
                    (4096, 1)
                } else {
                    (MAX_DATA_BYTES / MAX_DATA_SEGMENTS, MAX_DATA_SEGMENTS)
                };
                config[8..12].copy_from_slice(&size.to_le_bytes());
                config[12..16].copy_from_slice(&segs.to_le_bytes());
                config[20..24].copy_from_slice(&4096u32.to_le_bytes());
                let bytes = config
                    .get(off..off.checked_add(n).ok_or_else(|| bad("config overflow"))?)
                    .ok_or_else(|| bad("config range"))?;
                send(sock, code, &[&b[..12], bytes].concat())?;
            }
            _ => return Err(bad("unsupported control request")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn config_limits_and_partial_reads_describe_the_selected_volume() {
        let (mut sock, mut peer) = UnixStream::pair().unwrap();
        let mut setup = Setup {
            protocol: CONFIG,
            ..Default::default()
        };
        let mut get = |off: u32, n: u32| {
            let mut body = [off, n, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>();
            body.resize(12 + n as usize, 0);
            setup
                .apply(
                    &mut sock,
                    wire::Message {
                        code: 24,
                        body,
                        files: vec![],
                    },
                    0x12345678,
                )
                .unwrap();
            let mut reply = vec![0; 24 + n as usize];
            peer.read_exact(&mut reply).unwrap();
            assert_eq!(
                reply[..24],
                [24, 5, 12 + n, off, n, 0]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>()
            );
            reply.split_off(24)
        };
        let config = get(0, 256);
        assert_eq!(u64at(&config, 0), 0x12345678);
        assert_eq!(
            (u32at(&config, 8), u32at(&config, 12), u32at(&config, 20)),
            (4096, 32, 4096)
        );
        assert_eq!(u32at(&config, 8) * u32at(&config, 12), MAX_DATA_BYTES);
        for (off, n) in [(6, 16), (22, 18), (255, 1)] {
            assert_eq!(get(off, n), config[off as usize..(off + n) as usize]);
        }
    }
}

#[cfg(test)]
mod unbound_stop_tests {
    use super::*;
    use std::{net::Shutdown, os::fd::OwnedFd};

    #[test]
    fn before_bind_matches_checked_stop_cases() {
        // owner, valid request, configured base, expected reply
        let cases = include_str!("../../../proofs/guest-unbound-stop/cases.txt");
        for (i, want) in cases.trim().bytes().enumerate() {
            let (owner, valid, present) = (i & 4 != 0, i & 2 != 0, i & 1 != 0);
            let (mut sock, mut peer) = UnixStream::pair().unwrap();
            let (kick, kick_peer) = UnixStream::pair().unwrap();
            let (call, call_peer) = UnixStream::pair().unwrap();
            let backing = tempfile::tempfile().unwrap();
            let mut s = Setup {
                single_block: false,
                writable: false,
                owner,
                base: present.then_some(65534),
                n: Some(32),
                enabled: true,
                addresses: Some([16, 32, 64]),
                features: FEATURES & !SEG_MAX,
                protocol: CONFIG,
                region: Some(Region {
                    gpa: 2048,
                    user: 4096,
                    offset: 0,
                    len: 8192,
                    file: backing,
                }),
                kick: Some(File::from(OwnedFd::from(kick))),
                call: Some(File::from(OwnedFd::from(call))),
            };
            assert!(!s.ready());
            // Deliberately empty backing file: this stop needs no mapped ring.
            let result = s.apply(
                &mut sock,
                wire::Message {
                    code: 11,
                    body: if valid { vec![0; 8] } else { vec![1; 8] },
                    files: vec![],
                },
                8192,
            );
            sock.shutdown(Shutdown::Write).unwrap();
            let mut reply = Vec::new();
            peer.read_to_end(&mut reply).unwrap();
            assert_eq!(s.owner, owner);
            assert_eq!((s.features, s.protocol), (FEATURES & !SEG_MAX, CONFIG));
            assert_eq!(s.region.as_ref().unwrap().file.metadata().unwrap().len(), 0);
            if want == b'R' {
                result.unwrap();
                assert_eq!(
                    reply,
                    [11u32, 5, 8, 0, 65534]
                        .into_iter()
                        .flat_map(u32::to_le_bytes)
                        .collect::<Vec<_>>()
                );
                assert!(
                    !s.enabled
                        && s.base.is_none()
                        && s.n.is_none()
                        && s.addresses.is_none()
                        && s.kick.is_none()
                        && s.call.is_none()
                );
                for mut peer in [kick_peer, call_peer] {
                    peer.set_nonblocking(true).unwrap();
                    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
                }
            } else {
                assert_eq!(want, b'-');
                assert!(result.is_err() && reply.is_empty());
                assert!(s.enabled && s.kick.is_some() && s.call.is_some());
                assert_eq!(s.base, present.then_some(65534));
                assert_eq!(s.n, Some(32));
                assert_eq!(s.addresses, Some([16, 32, 64]));
            }
        }
    }
}
