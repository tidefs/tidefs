// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Run a live file receipt session against the clocked single-slot RTL port.
use std::io::{self, BufRead, BufReader, Write};
use std::num::NonZeroU64;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{
    Error, FreshMember, JoinCommand, JoinRegistration, JoinStatus, MemberIdentity, MemberReader,
    ReceiptOffer, VerifyInput, VerifyOffer, LABEL_AREA_BYTES,
};

struct Rtl {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    offer: VerifyOffer,
}
fn ctl(offer: &VerifyOffer) -> u8 {
    (offer[48] >> 3) & 15
}
fn decode<const N: usize>(s: &str) -> io::Result<[u8; N]> {
    if s.len() != 2 * N || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other(format!("bad RTL offer: {s}")));
    }
    let mut dst = [0; N];
    for (i, b) in dst.iter_mut().rev().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
    }
    Ok(dst)
}
struct Edge {
    before: VerifyOffer,
    sampled: VerifyInput,
    disposition: u8, // 0: no transfer, 1: accepted, 2: rejected
}
fn hex(line: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    for b in bytes.iter().rev() {
        write!(line, "{b:02x}")?;
    }
    Ok(())
}
impl Rtl {
    fn open(sim: std::ffi::OsString) -> io::Result<Self> {
        let mut child = Command::new("vvp")
            .arg(sim)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut idle = [0; 57];
        idle[32] = 6;
        idle[48] = 4 << 3;
        Ok(Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            offer: idle,
        })
    }
    fn tick(&mut self, input: &VerifyInput) -> io::Result<VerifyOffer> {
        let mut line = Vec::with_capacity(433);
        hex(&mut line, input)?;
        let edge = self.edge(line)?;
        assert_eq!(edge.disposition, 0);
        // A caller cannot assert START by writing the auxiliary input bus.
        let mut expected = *input;
        expected[32] &= !4;
        assert_eq!(edge.sampled, expected);
        Ok(edge.before)
    }
    fn descriptor(
        &mut self,
        command: &JoinCommand,
        reg: &JoinRegistration,
        live: bool,
        sideband: &VerifyInput,
    ) -> io::Result<Edge> {
        let mut line = Vec::with_capacity(1000);
        write!(line, "C {} ", u8::from(live))?;
        for field in [
            command.as_slice(),
            reg.expected.as_slice(),
            &reg.dataset.0,
            &reg.payload_len.to_le_bytes(),
            sideband.as_slice(),
        ] {
            hex(&mut line, field)?;
            line.push(b' ');
        }
        line.pop();
        self.edge(line)
    }
    fn edge(&mut self, mut line: Vec<u8>) -> io::Result<Edge> {
        line.push(b'\n');
        self.input.write_all(&line)?;
        self.input.flush()?;
        let mut row = String::new();
        self.output.read_line(&mut row)?;
        let fields: Vec<_> = row.split_whitespace().collect();
        let [pre, post, sample, status] = fields.as_slice() else {
            return Err(io::Error::other(format!("missing RTL samples: {row}")));
        };
        let before = decode(pre)?;
        assert_eq!(before, self.offer, "offer changed between clocks");
        self.offer = decode(post)?;
        Ok(Edge {
            before,
            sampled: decode(sample)?,
            disposition: status.parse().map_err(io::Error::other)?,
        })
    }
    fn close(mut self) -> io::Result<()> {
        drop(self.input);
        if self.child.wait()?.success() {
            Ok(())
        } else {
            Err(io::Error::other("RTL simulator failed"))
        }
    }
    fn frame(&mut self, image: &[u8; FRAME_BYTES]) -> io::Result<()> {
        let mut beats = 0;
        for n in 0..800 {
            let mut pins = [0; 216];
            // Include stalls; out-of-window valid/start and malformed counts must not count.
            if ctl(&self.offer) == 2 && n % 5 != 0 {
                pins[..32].copy_from_slice(&image[beats * 32..(beats + 1) * 32]);
                pins[32] = 6 | if beats == 127 { 16 } else { 0 };
                pins[33] = 4;
                self.tick(&pins)?;
                beats += 1;
                if beats == 128 {
                    // final leaf, right parent, root: 21 rounds
                    for _ in 0..21 {
                        assert_eq!(ctl(&self.offer), 0);
                        self.tick(&[0; 216])?;
                    }
                    return Ok(());
                }
            } else {
                pins[32] = if ctl(&self.offer) == 2 { 20 } else { 22 };
                self.tick(&pins)?;
            }
        }
        Err(io::Error::other("frame did not complete"))
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Late,
    Abort,
    Damaged,
    Early,
    Short,
    Aliased,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sim = std::env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::other("usage: rtl_join COMPILED_VVP"))?;
    let mut rtl = Rtl::open(sim)?;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("member");
    let id = MemberIdentity {
        pool: [1; 16],
        member: [2; 16],
    };
    let key = FrameKey {
        kind: Kind::Data,
        object: ObjectId([3; 16]),
        dataset: DatasetId([4; 16]),
        version: 5,
        ordinal: 7,
    };
    use Case::{Abort, Aliased, Damaged, Early, Late, Short};
    let cases = [Late, Abort, Aliased, Damaged, Early, Short];
    let data = b"identical bytes at separate placements";
    let store = FreshMember::create_new(
        &path,
        id,
        2 * LABEL_AREA_BYTES + (cases.len() * FRAME_BYTES) as u64,
    )?;
    let mut session = store.receipt_session(NonZeroU64::new(0xabcd000123451234).unwrap())?;
    let mut entries = Vec::new();
    let mut stale = None;
    let mut placements = Vec::new();
    let mut previous_command = None;
    for case in cases {
        let frame_key = if case == Early {
            FrameKey {
                kind: Kind::Metadata,
                dataset: DatasetId([0xed; 16]),
                ..key
            }
        } else {
            key
        };
        let p = session.prepare(frame_key, data)?;
        let b = p.binding();
        // For one queue position, store the exact bytes that belonged to its
        // predecessor, without changing its trusted owner or staging page.
        let write = if case == Aliased {
            p.submit_record(previous_command.unwrap())
        } else {
            p.submit()
        };
        let command = write.command();
        let local = write.persist()?;
        previous_command = Some(command);
        entries.push((case, b, command, local));
    }
    let second = entries[1].2;
    for (case, b, command, local) in entries {
        let head = session.command_head()?.unwrap();
        assert_eq!(head, command);
        let registration = session.head_registration()?.unwrap();
        let mut aux = [0; 216];
        if let Some(rx) = stale {
            ReceiptOffer::drive(&rx, &mut aux);
        }
        if case == Aliased {
            let before = session.command_positions();
            assert_ne!(registration.expected, head);
            let edge = rtl.descriptor(&head, &registration, true, &aux)?;
            assert_eq!(edge.disposition, 2);
            assert_eq!(edge.sampled[32] & 4, 0);
            assert_eq!(ctl(&rtl.offer), 4);
            // Revalidate the stored head before consuming it. No staging page
            // is fetched. The completion belongs to this registration, not to
            // the predecessor whose bytes were placed in its queue entry.
            assert!(session.reject_invalid_head()?);
            assert_eq!(session.command_positions(), (before.0, before.1 + 1));
            let completion = session.poll_completion()?.unwrap();
            assert_eq!(completion.binding, b);
            assert_eq!(completion.status, JoinStatus::Invalid);
            assert_eq!(*completion.digest(), [0; 32]);
            assert!(session.poll_completion()?.is_none());
            assert!(session.post_receipt(&b, &local).is_err());
            placements.push(b.placement);
            continue;
        }
        if case == Late {
            let pos = session.command_positions();
            // Direct START is not an alternate admission path, even if it is authentic.
            let bypass = b.join_start();
            rtl.tick(&bypass)?;
            assert_eq!(ctl(&rtl.offer), 4);
            let missing = rtl.descriptor(&head, &registration, false, &bypass)?;
            assert_eq!(missing.disposition, 0);
            assert_eq!(ctl(&rtl.offer), 4);
            let mut reject = |candidate: &JoinCommand| -> Result<(), Box<dyn std::error::Error>> {
                let edge = rtl.descriptor(candidate, &registration, true, &bypass)?;
                assert_eq!(edge.disposition, 2, "invalid descriptor accepted");
                assert_eq!(edge.sampled[32] & 4, 0);
                assert_eq!(ctl(&rtl.offer), 4);
                assert!(matches!(
                    session.observe_start(&head, ctl(&edge.before), &edge.sampled, ctl(&rtl.offer)),
                    Err(Error::ReceiptNotAdmitted)
                ));
                Ok(())
            };
            // A real, valid descriptor for a different queued operation, including its page.
            reject(&second)?;
            for i in 0..head.len() {
                let mut changed = head;
                changed[i] ^= 1;
                reject(&changed)?;
            }
            assert!(!session.reject_invalid_head()?); // bad observation, not a bad stored head
            assert_eq!(session.command_positions(), pos);
            assert!(matches!(
                session.post_receipt(&b, &local),
                Err(Error::ReceiptNotAdmitted)
            ));
            assert!(session.receipt_head()?.is_none());
        }
        let admitted = rtl.descriptor(&head, &registration, true, &aux)?;
        assert_eq!(admitted.disposition, 1);
        let start = admitted.sampled;
        // Only fetch staging bytes after the RTL accepts. The file adapter
        // independently checks every descriptor byte before exposing the image.
        let mut image = *session.resolve_join(&head)?.image;
        session.observe_start(&head, ctl(&admitted.before), &start, ctl(&rtl.offer))?;
        if case == Late {
            let next = session.head_registration()?.unwrap();
            let busy = rtl.descriptor(&second, &next, true, &[0; 216])?;
            assert_eq!(busy.disposition, 0);
            assert_eq!(busy.sampled[32] & 4, 0);
            assert_eq!(ctl(&rtl.offer), 2);
        }
        session.post_receipt(&b, &local)?;
        let rx = session.receipt_head()?.unwrap();
        if case == Damaged {
            image[64] ^= 1;
        }
        let mut pins = [0; 216];
        rx.drive(&mut pins);
        if matches!(case, Early | Damaged) {
            // No data-valid: an unrelated partial word and LAST must not count.
            let mut stalled = pins;
            stalled[0] = 77;
            stalled[32] = 16 | 32;
            let before = rtl.tick(&stalled)?;
            session.observe_receipt(&b, rx.position, &before, &stalled)?;
            assert_eq!(ctl(&rtl.offer), 2);
        }
        if case == Short {
            let mut short = pins;
            short[32] = 2 | 16; // valid + LAST on the first beat
            short[33] = 4;
            rtl.tick(&short)?;
        } else {
            rtl.frame(&image)?;
        }
        match case {
            Late | Abort => {
                assert_eq!(ctl(&rtl.offer), 0, "digest alone must not settle Join");
                // Change only one bit in each wire field, retaining the same frame and command.
                for bit in [0, 64, 128, 192, 256, 511] {
                    let mut other = rx;
                    other.record[bit / 8] ^= 1 << (bit % 8);
                    let mut wrong = [0; 216];
                    other.drive(&mut wrong);
                    rtl.tick(&wrong)?;
                    assert_eq!(ctl(&rtl.offer), 0, "foreign receipt bit {bit}");
                }
                let mut invalid = pins;
                invalid[151] &= !16;
                rtl.tick(&invalid)?;
                assert_eq!(ctl(&rtl.offer), 0, "receipt-valid required");
                if case == Late {
                    let before = rtl.tick(&pins)?;
                    session.observe_receipt(&b, rx.position, &before, &pins)?;
                    assert_eq!(ctl(&rtl.offer), 9);
                } else {
                    session.request_abort(&b)?;
                    let mut abort = start;
                    abort[32] = 0;
                    abort[215] |= 32;
                    rx.drive(&mut abort);
                    rtl.tick(&abort)?;
                    assert_eq!(ctl(&rtl.offer), 1);
                    assert_eq!(rtl.offer[32] & 7, 7);
                    assert_eq!(rtl.offer[..32], b.placement.frame.digest);
                }
            }
            Early => assert_eq!(ctl(&rtl.offer), 9),
            Aliased => unreachable!(),
            Short => {
                assert_eq!(ctl(&rtl.offer), 1);
                assert_eq!(rtl.offer[32] & 7, 1);
            }
            Damaged => {
                assert_eq!(ctl(&rtl.offer), 1);
                assert_eq!(rtl.offer[32] & 7, 5);
                assert_eq!(&rtl.offer[..32], blake3::hash(&image).as_bytes());
            }
        }
        let held = rtl.offer;
        rtl.tick(&pins)?;
        assert_eq!(rtl.offer, held, "late receipt changed held result");
        let mut take = [0; 216];
        take[32] = 1;
        let before = rtl.tick(&take)?;
        session.observe_take(&b, &before, &take, &rtl.offer)?;
        let completion = session.poll_completion()?.unwrap();
        assert_eq!(completion.binding, b);
        assert_eq!(
            completion.status,
            match case {
                Late | Early => JoinStatus::StableLocal,
                Abort => JoinStatus::Aborted,
                Damaged => JoinStatus::IntegrityMismatch,
                Short | Aliased => JoinStatus::Invalid,
            }
        );
        assert_eq!(
            session.discard_stale_receipt()?,
            matches!(case, Abort | Short)
        );
        assert!(session.poll_completion()?.is_none());
        stale = Some(rx);
        placements.push(b.placement);
    }
    assert!(session.head_registration()?.is_none());
    drop(
        session
            .try_finish()
            .ok()
            .ok_or_else(|| io::Error::other("unsettled writes"))?,
    );
    let reopened = MemberReader::open(&path, id)?;
    for p in placements {
        assert_eq!(reopened.read_frame(&p)?, data);
    }
    rtl.close()?;
    println!(
        "Dispatched five RTL joins, rejected one aliased queue head for its original owner, and reopened all six placements"
    );
    Ok(())
}
