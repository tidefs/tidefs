// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Run a live file receipt session against the clocked single-slot RTL port.
use std::io::{self, BufRead, BufReader, Write};
use std::num::NonZeroU64;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{
    FreshMember, JoinStatus, MemberIdentity, MemberReader, ReceiptOffer, VerifyInput, VerifyOffer,
    LABEL_AREA_BYTES,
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
fn decode(s: &str) -> io::Result<VerifyOffer> {
    if s.len() != 114 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(io::Error::other(format!("bad RTL offer: {s}")));
    }
    let mut dst = [0; 57];
    for (i, b) in dst.iter_mut().rev().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
    }
    Ok(dst)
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
        for b in input.iter().rev() {
            write!(line, "{b:02x}")?;
        }
        line.push(b'\n');
        self.input.write_all(&line)?;
        self.input.flush()?;
        let mut row = String::new();
        self.output.read_line(&mut row)?;
        let (pre, post) = row
            .trim_end()
            .split_once(' ')
            .ok_or_else(|| io::Error::other(format!("missing RTL samples: {row}")))?;
        let before = decode(pre)?;
        assert_eq!(before, self.offer, "offer changed between clocks");
        self.offer = decode(post)?;
        Ok(before)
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
    use Case::{Abort, Damaged, Early, Late, Short};
    let cases = [Late, Abort, Damaged, Early, Short];
    let data = b"identical bytes at separate placements";
    let store = FreshMember::create_new(
        &path,
        id,
        2 * LABEL_AREA_BYTES + (cases.len() * FRAME_BYTES) as u64,
    )?;
    let mut session = store.receipt_session(NonZeroU64::new(0xabcd000123451234).unwrap())?;
    let mut stale = None;
    let mut placements = Vec::new();
    for case in cases {
        let p = session.prepare(key, data)?;
        let b = p.binding();
        let write = p.submit();
        let command = write.command();
        let local = write.persist()?;
        let resolved = session.resolve_join(&command)?;
        let start = resolved.start;
        let mut image = *resolved.image;
        let mut init = start;
        if let Some(rx) = stale {
            ReceiptOffer::drive(&rx, &mut init);
        }
        let pre = rtl.tick(&init)?;
        session.observe_start(&command, ctl(&pre), &init, ctl(&rtl.offer))?;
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
                Short => JoinStatus::Invalid,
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
        "Retired five RTL joins: early and late StableLocal, Aborted, IntegrityMismatch, Invalid; reopened all placements"
    );
    Ok(())
}
