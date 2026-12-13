// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Run a live file receipt session against the clocked single-slot RTL port.
use std::io::{self, BufRead, BufReader, Write};
use std::num::NonZeroU64;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tidefs_canonical_frame::{DatasetId, FrameKey, Kind, ObjectId, FRAME_BYTES};
use tidefs_local_member::{
    CompletionRecord, CompletionTransfer, Error, FreshMember, JoinCommand, JoinRegistration,
    JoinStatus, MemberIdentity, MemberReader, ReceiptOffer, ReceiptSession, VerifyInput,
    VerifyOffer, WriteBinding, LABEL_AREA_BYTES,
};

#[path = "rtl_join/pool.rs"]
mod pool;

#[derive(Clone, Copy)]
enum Simulator<'a> {
    Vvp(&'a std::ffi::OsStr),
    Native(&'a std::ffi::OsStr),
}

struct Rtl {
    published: u64,
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    offer: VerifyOffer,
    request: Option<Read>,
    completion: Option<CompletionRecord>,
}
// A pool owns its private simulator. Close the pipe and reap it even when
// transport loss fences the pool and it is dropped without a clean handover.
impl Drop for Rtl {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.wait();
    }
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Read {
    tag: u128,
    address: u64,
}
fn tag(b: &WriteBinding) -> u128 {
    u128::from(b.operation.get()) << 64 | u128::from(b.session.get())
}
impl Read {
    fn parse(s: &str) -> io::Result<Option<Self>> {
        if s.len() != 49 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(io::Error::other("bad read offer"));
        }
        if s.bytes().all(|b| b == b'0') {
            return Ok(None);
        }
        if &s[..1] != "1" {
            return Err(io::Error::other("invalid read offer"));
        }
        Ok(Some(Self {
            tag: u128::from_str_radix(&s[1..33], 16).map_err(io::Error::other)?,
            address: u64::from_str_radix(&s[33..], 16).map_err(io::Error::other)?,
        }))
    }
}
fn record(s: &str) -> io::Result<Option<CompletionRecord>> {
    if s.len() == 129 && s.bytes().all(|b| b == b'0') {
        return Ok(None);
    }
    let payload = s
        .strip_prefix('1')
        .ok_or_else(|| io::Error::other("invalid completion offer"))?;
    Ok(Some(decode(payload)?))
}
struct Edge {
    before: VerifyOffer,
    after_control: u8,
    sampled: VerifyInput,
    read: Option<Read>,
    completion: Option<CompletionRecord>,
    word: u32,
    receipt_taken: bool,
    receipt_discarded: bool,
    disposition: u8, // bit 0/1: accept/reject, bit 2/3/4: arm/close/release, bit 5/6: write/read OK
}
fn hex(line: &mut Vec<u8>, bytes: &[u8]) -> io::Result<()> {
    for b in bytes.iter().rev() {
        write!(line, "{b:02x}")?;
    }
    Ok(())
}
impl Rtl {
    fn open(sim: Simulator<'_>) -> io::Result<Self> {
        let mut command = match sim {
            Simulator::Vvp(image) => {
                let mut vvp = Command::new("vvp");
                vvp.arg(image);
                vvp
            }
            Simulator::Native(program) => Command::new(program),
        };
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut idle = [0; 57];
        idle[32] = 6;
        idle[48] = 4 << 3;
        Ok(Self {
            published: 0,
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            offer: idle,
            request: None,
            completion: None,
        })
    }
    fn tick(&mut self, input: &VerifyInput) -> io::Result<VerifyOffer> {
        let mut line = Vec::with_capacity(433);
        hex(&mut line, input)?;
        let edge = self.edge(line)?;
        assert_eq!(edge.disposition, 0);
        // A caller cannot assert START by writing the auxiliary input bus.
        let mut expected = *input;
        expected[..32].fill(0);
        expected[151] &= 15;
        expected[152..216].fill(0); // raw receipt and ABORT are not inputs
        assert!(!edge.receipt_taken);
        expected[32] &= 8; // only reset passes through
        expected[33] &= 0xf8;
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
        let (position, _) = reg.ring_window();
        let mut line = Vec::with_capacity(1100);
        write!(
            line,
            "C {} {} {position:016x} ",
            u8::from(live),
            u8::from(reg.matches_stored(command))
        )?;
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
        let input = self.input.as_mut().expect("simulator input closed");
        input.write_all(&line)?;
        input.flush()?;
        let mut row = String::new();
        self.output.read_line(&mut row)?;
        let fields: Vec<_> = row.split_whitespace().collect();
        let [pre, post, sample, status, read, next_read, completion, next_completion, word, published] =
            fields.as_slice()
        else {
            return Err(io::Error::other(format!("missing RTL samples: {row}")));
        };
        let before = decode(pre)?;
        assert_eq!(before, self.offer, "offer changed between clocks");
        self.offer = decode(post)?;
        self.published = u64::from_str_radix(published, 16).map_err(io::Error::other)?;
        self.request = Read::parse(next_read)?;
        let incoming = record(completion)?;
        let sampled: VerifyInput = decode(sample)?;
        if sampled[32] & 8 == 0 {
            assert_eq!(self.completion, incoming, "record changed between clocks");
        }
        self.completion = record(next_completion)?;
        let flags = u16::from_str_radix(status, 16).map_err(io::Error::other)?;
        Ok(Edge {
            before,
            after_control: ctl(&self.offer),
            sampled,
            completion: incoming,
            read: Read::parse(read)?,
            word: u32::from_str_radix(word, 16).map_err(io::Error::other)?,
            disposition: (flags & 127) as u8,
            receipt_discarded: flags & 256 != 0,
            receipt_taken: flags & 128 != 0,
        })
    }
    fn arm(&mut self, session: u64) -> io::Result<bool> {
        let mut line = format!("A {session:016x} ").into_bytes();
        hex(&mut line, &[0; 216])?;
        let edge = self.edge(line)?;
        assert!(matches!(edge.disposition, 0 | 4));
        Ok(edge.disposition == 4)
    }
    fn register_word(
        &mut self,
        session: u64,
        address: u16,
        strobe: u8,
        data: u32,
    ) -> io::Result<bool> {
        let edge = self.control_receipt(
            Some((session, address, strobe, data)),
            None,
            false,
            &[0; 216],
        )?;
        Ok(edge.disposition == 32)
    }
    fn control_receipt(
        &mut self,
        write: Option<(u64, u16, u8, u32)>,
        rx: Option<(ReceiptOffer, bool)>,
        discard: bool,
        aux: &VerifyInput,
    ) -> io::Result<Edge> {
        let (id, addr, strobe, data) = write.unwrap_or_default();
        let mut line = format!(
            "I {} {id:016x} {addr:03x} {strobe:x} {data:08x} {} {} ",
            u8::from(write.is_some()),
            u8::from(rx.is_some()),
            u8::from(rx.is_some_and(|(_, head)| head))
        )
        .into_bytes();
        write!(
            line,
            "{} {:016x} ",
            u8::from(discard),
            rx.map_or(0, |(r, _)| r.position)
        )?;
        hex(&mut line, &rx.map_or([0; 64], |(r, _)| r.record))?;
        line.push(b' ');
        hex(&mut line, aux)?;
        let edge = self.edge(line)?;
        assert!(matches!(edge.disposition, 0 | 32));
        Ok(edge)
    }
    fn receipt(
        &mut self,
        session: &ReceiptSession,
        rx: ReceiptOffer,
        aux: &VerifyInput,
    ) -> Result<Edge, Error> {
        Ok(self.control_receipt(
            None,
            Some((rx, session.matches_receipt_head(&rx)?)),
            false,
            aux,
        )?)
    }
    fn abort(
        &mut self,
        session: &mut ReceiptSession,
        b: &WriteBinding,
        rx: Option<ReceiptOffer>,
    ) -> Result<Edge, Error> {
        let head = rx
            .map(|r| session.matches_receipt_head(&r).map(|h| (r, h)))
            .transpose()?;
        let mut transfer = None;
        session.write_abort(b, |owner, addr, data| {
            let edge = self.control_receipt(
                Some((owner.get(), addr, 15, data)),
                if addr == 0x108 { head } else { None },
                false,
                &[0; 216],
            )?;
            if edge.disposition != 32 {
                return Err(io::Error::other("abort register write refused"));
            }
            if addr == 0x108 {
                transfer = Some(edge);
            }
            Ok(())
        })?;
        transfer.ok_or(Error::InvalidJoinTransfer)
    }
    fn read_word(&mut self, owner: NonZeroU64, address: u16) -> io::Result<u32> {
        let edge = self.edge(format!("G {:016x} {address:03x}", owner.get()).into_bytes())?;
        match edge.disposition {
            64 => Ok(edge.word),
            0 if edge.word == 0 => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "register read refused",
            )),
            _ => Err(io::Error::other("bad register read response")),
        }
    }
    fn consumer(&mut self, session: &ReceiptSession) -> Result<u64, Error> {
        session.read_command_consumer(|id, address| self.read_word(id, address))
    }
    fn decided(&mut self, session: &ReceiptSession) -> Result<u64, Error> {
        session.read_admission_position(|id, address| self.read_word(id, address))
    }
    fn observe_start(
        &mut self,
        session: &mut ReceiptSession,
        record: &JoinCommand,
        edge: &Edge,
    ) -> Result<(), Error> {
        session.observe_rtl_start(
            record,
            ctl(&edge.before),
            &edge.sampled,
            edge.after_control,
            |id, address| self.read_word(id, address),
        )
    }
    fn publish(&mut self, (owner, position): (NonZeroU64, u64)) -> io::Result<()> {
        let session = owner.get();
        let old = self.published;
        assert!(self.register_word(session, 0x50, 15, position as u32)?);
        assert_eq!(self.published, old);
        assert!(self.register_word(session, 0x54, 15, (position >> 32) as u32)?);
        assert_eq!(self.published, position);
        Ok(())
    }
    fn publish_receipts(&mut self, session: &ReceiptSession) -> Result<(), Error> {
        let (owner, pos) = session.receipt_publication()?;
        for (addr, word) in [(0x90, pos as u32), (0x94, (pos >> 32) as u32)] {
            if !self.register_word(owner.get(), addr, 15, word)? {
                return Err(io::Error::other("receipt publication refused").into());
            }
        }
        Ok(())
    }
    fn receipt_cursor(&mut self, session: &ReceiptSession) -> Result<u64, Error> {
        session.read_receipt_consumer(|id, address| self.read_word(id, address))
    }
    fn close_admission(&mut self, id: u64) -> io::Result<bool> {
        let edge = self.edge(format!("Q {id:016x}").into_bytes())?;
        assert!(matches!(edge.disposition, 0 | 8));
        Ok(edge.disposition == 8)
    }
    fn release(&mut self, id: u64) -> io::Result<bool> {
        let edge = self.edge(format!("R {id:016x}").into_bytes())?;
        assert!(matches!(edge.disposition, 0 | 16));
        Ok(edge.disposition == 16)
    }
    fn expect_stale(&mut self, raw: &JoinCommand, reg: &JoinRegistration) -> io::Result<()> {
        assert!(reg.matches_stored(raw));
        let edge = self.descriptor(raw, reg, true, &[0; 216])?;
        assert_eq!(edge.disposition, 2, "replayed owner started a Join");
        assert_eq!(edge.sampled[32] & 4, 0);
        assert_eq!(ctl(&self.offer), 4);
        assert!(
            self.request.is_none() && self.completion.is_none(),
            "stale owner received credit"
        );
        Ok(())
    }
    fn ready(&mut self, id: u64, pos: u64, aux: &VerifyInput) -> io::Result<Edge> {
        let mut line = format!("D {id:016x} {pos:016x} ").into_bytes();
        hex(&mut line, aux)?;
        self.edge(line)
    }
    fn return_completions(&mut self, session: &ReceiptSession) -> Result<(), Error> {
        session.acknowledge_completions(|id, addr, word| {
            if self.register_word(id.get(), addr, 15, word)? {
                Ok(())
            } else {
                Err(io::Error::other("completion consumer commit refused"))
            }
        })?;
        session.confirm_completion_credit(|id, addr| self.read_word(id, addr))
    }
    fn reconcile(
        &mut self,
        session: &mut ReceiptSession,
        b: &WriteBinding,
        pos: u64,
        edge: &Edge,
        wire: &CompletionRecord,
    ) -> Result<(), Error> {
        let after = self.offer;
        session.observe_rtl_completion(
            b,
            CompletionTransfer {
                position: pos,
                before: &edge.before,
                sampled: &edge.sampled,
                after: &after,
                record: wire,
            },
            |id, addr| self.read_word(id, addr),
        )
    }
    fn receive(
        &mut self,
        session: &mut ReceiptSession,
        b: &WriteBinding,
    ) -> Result<CompletionRecord, Box<dyn std::error::Error>> {
        let held = self.completion.expect("missing completion for held Join");
        // Auxiliary TAKE and a different abort are not credit to consume the record.
        let mut noise = [0; 216];
        noise[32] = 7;
        noise[215] = 32;
        for _ in 0..3 {
            self.tick(&noise)?;
            assert_eq!(self.completion, Some(held));
        }
        assert!(session.poll_completion()?.is_none());
        let (owner, pos) = session.completion_destination(b)?;
        for (id, wrong) in [(owner.get() ^ 1, pos), (owner.get(), pos ^ 64)] {
            let stalled = self.ready(id, wrong, &[0; 216])?;
            assert_eq!(
                stalled.sampled[32] & 1,
                0,
                "wrong completion destination took slot"
            );
            assert_eq!(self.completion, Some(held));
        }
        let edge = self.ready(owner.get(), pos, &[0; 216])?;
        let wire = edge.completion.expect("no completion on ready");
        assert_eq!(wire, held);
        self.reconcile(session, b, pos, &edge, &wire)?;
        assert_eq!(self.completion, None);
        let empty = self.ready(owner.get(), pos, &[0; 216])?;
        assert!(empty.completion.is_none());
        assert_eq!(empty.sampled[32] & 1, 0);
        Ok(wire)
    }
    fn close(mut self) -> io::Result<()> {
        drop(self.input.take());
        if self.child.wait()?.success() {
            Ok(())
        } else {
            Err(io::Error::other("RTL simulator failed"))
        }
    }
    fn memory(
        &mut self,
        ready: bool,
        response: Option<(Read, u8, [u8; 32])>,
        aux: &VerifyInput,
    ) -> io::Result<Edge> {
        let (r, count, data) = response.unwrap_or((Read { address: 0, tag: 0 }, 0, [0; 32]));
        let mut line = Vec::new();
        write!(
            line,
            "M {} {} {:032x} {:016x} {:02x} ",
            u8::from(ready),
            u8::from(response.is_some()),
            r.tag,
            r.address,
            count
        )?;
        hex(&mut line, &data)?;
        line.push(b' ');
        hex(&mut line, aux)?;
        self.edge(line)
    }
    fn frame(
        &mut self,
        session: &ReceiptSession,
        b: &WriteBinding,
        base: u64,
        case: Case,
        mut delayed: Option<(Read, [u8; 32])>,
    ) -> Result<[u8; 32], Box<dyn std::error::Error>> {
        let tag = tag(b);
        let mut beats = 0;
        let mut hash = blake3::Hasher::new();
        for _ in 0..800 {
            let Some(r) = self.request else {
                self.tick(&[0; 216])?;
                continue;
            };
            // Address is observed from the DUT, not supplied by the Rust loop.
            assert_eq!(
                r,
                Read {
                    tag,
                    address: base + beats * 32
                },
                "wrong staging read"
            );
            let poison = [0xff; 32];
            let mut aux = [0; 216];
            aux[..32].fill(0xaa);
            aux[32] = 22;
            aux[33] = 4;
            // Leave each request unaccepted for one edge. Even an exact
            // speculative response is not a beat until the request is issued.
            let paused = self.memory(false, Some((r, 32, poison)), &aux)?;
            assert_eq!(paused.read, Some(r));
            assert_eq!(self.request, Some(r));
            assert_eq!(paused.sampled[32] & 2, 0);
            let issued = self.memory(true, None, &aux)?;
            assert_eq!(issued.read, Some(r));
            assert_eq!(self.request, None);
            let mut data = session.read_staging_beat(r.tag, r.address)?;
            if let Some((old, bytes)) = delayed.take() {
                assert_eq!(old.address, r.address, "expected the same staging page");
                assert_eq!(old.tag as u64, r.tag as u64);
                assert_ne!(old.tag, r.tag);
                assert_ne!(bytes, data);
                let late = self.memory(true, Some((old, 32, bytes)), &aux)?;
                assert_eq!(
                    late.sampled[32] & 2,
                    0,
                    "retired operation supplied a beat for reused page"
                );
                assert_eq!(self.request, None);
            }
            if beats == 0 || beats == 127 {
                for stale in [
                    Read {
                        tag: r.tag ^ 1,
                        ..r
                    },
                    Read {
                        address: r.address ^ 32,
                        ..r
                    },
                ] {
                    let ignored = self.memory(true, Some((stale, 32, poison)), &aux)?;
                    assert_eq!(ignored.read, None);
                    assert_eq!(ignored.sampled[32] & 2, 0, "foreign response became data");
                    assert_eq!(self.request, None);
                }
            }
            if case == Case::Damaged && beats == 2 {
                data[0] ^= 1;
            }
            let count = if case == Case::Short { 17 } else { 32 };
            let got = self.memory(true, Some((r, count, data)), &aux)?;
            assert_eq!(got.read, None);
            assert_eq!(got.sampled[..32], data);
            assert_eq!(
                got.sampled[32] & 0x12,
                2 | if beats == 127 { 16 } else { 0 }
            );
            assert_eq!(
                (u16::from_le_bytes([got.sampled[32], got.sampled[33]]) >> 5) & 63,
                u16::from(count)
            );
            hash.update(&data);
            beats += 1;
            if case == Case::Short {
                assert!(self.request.is_none());
                return Ok([0; 32]);
            }
            if beats == 128 {
                for _ in 0..21 {
                    assert_eq!(ctl(&self.offer), 0);
                    assert!(self.request.is_none());
                    self.tick(&[0; 216])?;
                }
                return Ok(*hash.finalize().as_bytes());
            }
        }
        Err(io::Error::other("staging stream did not complete").into())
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

// Keep an actual response from an issued read across abort, take and page
// reuse. Its bytes and token come from the old operation, not a crafted reply.
fn abort_outstanding_read(
    rtl: &mut Rtl,
    session: &mut ReceiptSession,
    key: FrameKey,
) -> Result<(Read, [u8; 32], WriteBinding), Box<dyn std::error::Error>> {
    let p = session.prepare(key, b"retired staging image")?;
    let b = p.binding();
    let submitted = p.submit();
    let cmd = submitted.command();
    let local = submitted.persist()?;
    let registration = session.head_registration()?.unwrap();
    rtl.expect_stale(&cmd, &registration)?; // no session installed, despite an authentic head
    assert!(
        matches!(rtl.consumer(session),Err(Error::Io(e)) if e.kind()==io::ErrorKind::PermissionDenied)
    );
    assert!(!rtl.arm(0)?);
    assert!(rtl.arm(b.session.get())?);
    // A genuine stored head is not visible until BOTH words are written.
    let id = b.session.get();
    assert!(!rtl.register_word(id, 0x54, 15, 0)?); // no prior low
    let (owner, producer) = session.command_publication()?;
    assert_eq!((owner, producer), (b.session, 1));
    assert!(rtl.register_word(id, 0x50, 15, producer as u32)?);
    rtl.expect_stale(&cmd, &registration)?;
    assert!(!rtl.register_word(id ^ 1, 0x54, 15, 0)?); // not this session's write
    rtl.expect_stale(&cmd, &registration)?;
    assert!(rtl.register_word(id, 0x54, 15, 0)?);
    assert_eq!(rtl.published, producer);
    assert!(!rtl.close_admission(id)?, "closed with a published head");
    let start = rtl.descriptor(&cmd, &registration, true, &[0; 216])?;
    assert_eq!(start.disposition, 1);
    assert!(matches!(
        session.write_abort(&b, |_, _, _| panic!(
            "unadmitted file binding wrote an abort"
        )),
        Err(Error::ReceiptNotAdmitted)
    ));
    // The device has consumed the command. Merely reading that fact does not
    // consume the file head or authorize a staging read: observe_start must.
    assert_eq!(rtl.consumer(session)?, 1);
    assert_eq!(session.command_positions(), (1, 0));
    assert!(matches!(
        session.read_staging_beat(tag(&b), rtl.request.unwrap().address),
        Err(Error::ReceiptNotAdmitted)
    ));
    // The start snapshot is genuine. A lost read of the admission register
    // is still not permission to hand off a receipt or consume the file head.
    let unread = session.observe_rtl_start(
        &cmd,
        ctl(&start.before),
        &start.sampled,
        start.after_control,
        |owner, address| {
            if address == 0x10c {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            rtl.read_word(owner, address)
        },
    );
    assert!(matches!(unread,Err(Error::Io(e)) if e.kind()==io::ErrorKind::Interrupted));
    assert_eq!(session.command_positions(), (1, 0));
    assert!(matches!(
        session.post_receipt(&b, &local),
        Err(Error::ReceiptNotAdmitted)
    ));
    rtl.observe_start(session, &cmd, &start)?;
    // Forge the correct tag and ABORT at the auxiliary input. Neither the
    // verifier nor the staging reader may obey it, even before read issue.
    let mut bypass = start.sampled;
    bypass[215] |= 32;
    bypass[32] = 0;
    let read = rtl.request;
    let raw = rtl.memory(false, None, &bypass)?;
    assert_eq!(
        raw.sampled[215] & 32,
        0,
        "raw auxiliary abort reached verifier"
    );
    assert!(rtl.completion.is_none());
    assert_eq!(rtl.request, read, "raw abort cancelled staging read");
    let issued = rtl
        .memory(true, None, &[0; 216])?
        .read
        .expect("missing first read");
    let bytes = session.read_staging_beat(issued.tag, issued.address)?;
    assert_eq!(rtl.request, None);
    assert!(!rtl.arm(42)?);
    // Lose the register sequence at the high word; the host must suppress
    // new receipts without retiring the operation. Retry all three words.
    let err = session.write_abort(&b, |owner, addr, data| {
        let mask = if addr == 0x104 { 3 } else { 15 };
        if !rtl.register_word(owner.get(), addr, mask, data)? {
            return Err(io::Error::other("short abort register write"));
        }
        Ok(())
    });
    assert!(matches!(err, Err(Error::Io(_))));
    assert!(!rtl.register_word(id, 0x108, 15, 1)?);
    assert!(matches!(
        session.post_receipt(&b, &local),
        Err(Error::ReceiptUnavailable)
    ));
    // A foreign session cannot trigger an armed pair; the addressed retry
    // below replaces it. A full command for a different operation is a no-op.
    assert!(rtl.register_word(id, 0x100, 15, b.operation.get() as u32)?);
    assert!(rtl.register_word(id, 0x104, 15, 0)?);
    assert!(!rtl.register_word(id ^ 1, 0x108, 15, 1)?);
    assert!(rtl.register_word(id, 0x100, 15, b.operation.get() as u32)?);
    assert!(rtl.register_word(id, 0x104, 15, 1)?);
    assert!(rtl.register_word(id, 0x108, 15, 1)?);
    assert!(rtl.completion.is_none());
    assert!(session.poll_completion()?.is_none());
    let edge = rtl.abort(session, &b, None)?;
    assert_ne!(edge.sampled[215] & 32, 0);
    assert_eq!(edge.sampled[32] & 2, 0);
    assert_eq!(ctl(&rtl.offer), 1);
    assert_eq!(rtl.offer[32] & 7, 7);
    assert_eq!(rtl.offer[..32], [0; 32]);
    let held = rtl.completion.expect("missing abort record");
    assert!(!rtl.register_word(id, 0x108, 15, 1)?); // consumed pair
    let duplicate = rtl.abort(session, &b, None)?;
    assert_eq!(duplicate.sampled[215] & 32, 0);
    assert_eq!(rtl.completion, Some(held));
    let record = rtl.receive(session, &b)?;
    let done = session.poll_completion()?.unwrap();
    rtl.return_completions(session)?;
    assert_eq!(done.record(), &record);
    assert_eq!(done.binding, b);
    assert_eq!(done.status, JoinStatus::Aborted);
    assert!(session.post_receipt(&b, &local).is_err());
    assert!(matches!(
        session.read_staging_beat(issued.tag, issued.address),
        Err(Error::ReceiptBindingMismatch)
    ));
    assert!(!rtl.arm(b.session.get())?); // idle reconfiguration must not rewind the watermark
    assert!(!rtl.arm(42)?);
    rtl.expect_stale(&cmd, &registration)?;
    Ok((issued, bytes, b))
}
// Host queues can be empty although a response from an issued read has not
// crossed the RTL port. Clean release must wait for that exact transaction.
fn drain_retired_read(
    rtl: &mut Rtl,
    id: MemberIdentity,
    key: FrameKey,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let writer = FreshMember::create_new(&path, id, 2 * LABEL_AREA_BYTES + FRAME_BYTES as u64)?;
    let epoch = NonZeroU64::new(73).unwrap();
    let mut session = writer.receipt_session(epoch)?;
    let (issued, bytes, owner) = abort_outstanding_read(rtl, &mut session, key)?;
    session.begin_drain()?;
    let closing = session.close_request()?.unwrap();
    assert!(rtl.close_admission(closing.get())?);
    session.observe_close(closing)?;
    let release = session.release_request()?.expect("host queues still live");
    assert!(
        !rtl.release(release.get())?,
        "released before aborted read returned"
    );
    assert!(!rtl.arm(74)?);
    for wrong in [
        Read {
            tag: issued.tag ^ 1,
            ..issued
        },
        Read {
            address: issued.address ^ 32,
            ..issued
        },
        Read {
            tag: issued.tag ^ (1u128 << 64),
            ..issued
        },
    ] {
        let edge = rtl.memory(false, Some((wrong, 32, bytes)), &[0; 216])?;
        assert_eq!(edge.sampled[32] & 2, 0);
        assert!(
            !rtl.release(release.get())?,
            "foreign response drained read"
        );
    }
    let returned = rtl.memory(false, Some((issued, 32, bytes)), &[0; 216])?;
    assert_eq!(returned.sampled[32] & 2, 0);
    assert!(rtl.request.is_none() && rtl.completion.is_none());
    assert!(rtl.release(release.get())?);
    session.observe_release(release)?;
    assert!(session.poll_completion()?.is_none());
    drop(
        session
            .try_finish()
            .ok()
            .ok_or_else(|| io::Error::other("writer not released"))?,
    );
    assert_eq!(
        MemberReader::open(&path, id)?.read_frame(&owner.placement)?,
        b"retired staging image"
    );
    Ok(())
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Loss {
    CorruptStable,
    LostProducerRead,
    WrongProducer,
    ResetStable,
    ResetInvalid,
}
// Drive an already-admitted frame to the held StableLocal result.
fn finish_hash(
    rtl: &mut Rtl,
    session: &mut ReceiptSession,
    b: &WriteBinding,
    command: &JoinCommand,
    local: &tidefs_local_member::LocalReceipt,
) -> Result<(), Box<dyn std::error::Error>> {
    session.post_receipt(b, local)?;
    rtl.publish_receipts(session)?;
    let rx = session.receipt_head()?.unwrap();
    let edge = rtl.receipt(session, rx, &[0; 216])?;
    session.observe_rtl_receipt(
        b,
        rx.position,
        &edge.before,
        &edge.sampled,
        edge.receipt_taken,
    )?;
    let address = u64::from_le_bytes(command[24..32].try_into().unwrap());
    rtl.frame(session, b, address, Case::Early, None)?;
    assert_eq!(ctl(&rtl.offer), 9);
    Ok(())
}
/// Exercise uncertain completion delivery without reusing the failed session.
/// Both writes are already on disk. Neither may become a published result.
fn lost_completion(
    rtl: &mut Rtl,
    id: MemberIdentity,
    key: FrameKey,
    loss: Loss,
) -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("member");
    let store = FreshMember::create_new(&path, id, 2 * LABEL_AREA_BYTES + 2 * FRAME_BYTES as u64)?;
    let reset = matches!(loss, Loss::ResetStable | Loss::ResetInvalid);
    let mut session = store.receipt_session(
        NonZeroU64::new(match loss {
            Loss::CorruptStable => 11,
            Loss::ResetStable => 12,
            Loss::ResetInvalid => 13,
            Loss::LostProducerRead => 14,
            Loss::WrongProducer => 15,
        })
        .unwrap(),
    )?;
    let first = session.prepare(key, b"fenced but not delivered")?;
    let b = first.binding();
    let write = if loss == Loss::ResetInvalid {
        let mut malformed = first.command();
        malformed[120] = 1;
        first.submit_record(malformed)
    } else {
        first.submit()
    };
    let command = write.command();
    let local = write.persist()?;
    let second = session.prepare(key, b"still queued")?;
    let pending = second.binding();
    second.submit().persist()?;
    assert!(rtl.arm(b.session.get())?);
    rtl.publish(session.command_publication()?)?;
    let admitted = rtl.descriptor(
        &command,
        &session.head_registration()?.unwrap(),
        true,
        &[0; 216],
    )?;
    if loss == Loss::ResetInvalid {
        assert_eq!(admitted.disposition, 2);
        assert_eq!(rtl.request, None);
        assert!(matches!(
            session.post_receipt(&b, &local),
            Err(Error::ReceiptNotAdmitted)
        ));
    } else {
        assert_eq!(admitted.disposition, 1);
        rtl.observe_start(&mut session, &command, &admitted)?;
        finish_hash(rtl, &mut session, &b, &command, &local)?;
    }
    let positions = session.command_positions();
    let held = rtl.completion.expect("missing terminal record");
    let status = if loss == Loss::ResetInvalid {
        JoinStatus::Invalid
    } else {
        JoinStatus::StableLocal
    };
    assert_eq!(held[24..28], (status as u32).to_le_bytes());
    let mut control = [0; 216];
    if reset {
        control[32] = 8;
    }
    let (owner, pos) = session.completion_destination(&b)?;
    let edge = rtl.ready(owner.get(), pos, &control)?;
    if reset {
        assert_eq!(edge.completion, None, "reset transferred a held record");
        assert_eq!(edge.sampled[32] & 9, 8);
        assert!(matches!(
            session.observe_control(&edge.sampled),
            Err(Error::ReceiptSessionQuarantined)
        ));
    } else if matches!(loss, Loss::LostProducerRead | Loss::WrongProducer) {
        // The correct bytes transferred. Only the subsequent low-word read
        // is lost or stale. Neither failure permits polling or a second take.
        let wire = edge.completion.expect("not transferred");
        assert_eq!(wire, held);
        let after = rtl.offer;
        let result = session.observe_rtl_completion(
            &b,
            CompletionTransfer {
                position: pos,
                before: &edge.before,
                sampled: &edge.sampled,
                after: &after,
                record: &wire,
            },
            |id, addr| {
                let word = rtl.read_word(id, addr)?;
                if addr != 0x0d0 {
                    return Ok(word);
                }
                if loss == Loss::WrongProducer {
                    Ok(pos as u32)
                } else {
                    Err(io::Error::from(io::ErrorKind::TimedOut))
                }
            },
        );
        if loss == Loss::WrongProducer {
            assert!(matches!(result, Err(Error::InvalidJoinTransfer)));
        } else {
            assert!(matches!(result,Err(Error::Io(e)) if e.kind()==io::ErrorKind::TimedOut));
        }
    } else {
        let mut damaged = edge.completion.expect("not transferred");
        assert_eq!(damaged, held);
        damaged[28] ^= 1; // corrupt a reserved wire bit *after* RTL took the slot
        assert!(matches!(
            rtl.reconcile(&mut session, &b, pos, &edge, &damaged),
            Err(Error::InvalidJoinCompletion)
        ));
    }
    assert_eq!(ctl(&rtl.offer), 4);
    assert_eq!(rtl.completion, None);
    assert!(matches!(
        session.poll_completion(),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.command_publication(),
        Err(Error::ReceiptSessionQuarantined)
    ));
    // Even replay of the good bytes and otherwise correct take samples cannot revive it.
    let mut take = [0; 216];
    take[32] = 1;
    assert!(matches!(
        session.observe_record_take(&b, &edge.before, &take, &rtl.offer, &held),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert_eq!(session.command_positions(), positions);
    let session = session
        .try_finish()
        .err()
        .ok_or_else(|| io::Error::other("unsettled session released writer"))?;
    let unresolved = session.outstanding().collect::<Vec<_>>();
    assert_eq!(unresolved.len(), 2);
    assert!(unresolved.contains(&&b) && unresolved.contains(&&pending));
    drop(session);
    let reopened = MemberReader::open(&path, id)?;
    assert_eq!(
        reopened.read_frame(&b.placement)?,
        b"fenced but not delivered"
    );
    assert_eq!(reopened.read_frame(&pending.placement)?, b"still queued");
    assert!(matches!(
        reopened.recover_root(0),
        Err(Error::NoPublishedRoot)
    ));
    Ok(())
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let usage = || {
        io::Error::other(
            "usage: rtl_join {COMPILED_VVP | --native PROGRAM} [--handoff-only | --card CARD_VVP]",
        )
    };
    let first = args.next().ok_or_else(usage)?;
    #[cfg(feature = "named-pool")]
    if first == "--linux-block" || first == "--linux-file" {
        if args.next().is_some() {
            return Err(usage().into());
        }
        return pool::card::named::run(first == "--linux-file");
    }
    let program;
    let sim = if first == "--native" {
        program = args.next().ok_or_else(usage)?;
        Simulator::Native(&program)
    } else {
        Simulator::Vvp(&first)
    };
    let handoff_only = match args.next() {
        None => false,
        Some(arg) if arg == "--card" => {
            let image = args.next().ok_or_else(usage)?;
            if args.next().is_some() {
                return Err(usage().into());
            }
            return pool::card::run(sim, &image);
        }
        Some(arg) if arg == "--handoff-only" && args.next().is_none() => true,
        _ => return Err(usage().into()),
    };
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
    let cases = [Late, Short, Aliased, Damaged, Early, Abort];
    let data = b"identical bytes at separate placements";
    let store = FreshMember::create_new(
        &path,
        id,
        2 * LABEL_AREA_BYTES + ((2 + cases.len()) * FRAME_BYTES) as u64,
    )?;
    let first = NonZeroU64::new(0xabcd000123451234).unwrap();
    let fresh = NonZeroU64::new(first.get() + 1).unwrap();
    let mut session = store.receipt_session(first)?;
    let (old_read, old_bytes, retired) = abort_outstanding_read(&mut rtl, &mut session, key)?;
    // Preparing consumes an identity but not a command queue position.
    let positions = session.command_positions();
    let skipped = session.prepare(key, b"not submitted")?.binding().operation;
    assert_eq!(session.command_positions(), positions);
    let mut delayed = Some((old_read, old_bytes));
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
    session.begin_drain()?;
    assert!(matches!(
        session.prepare(key, b"must not enter queue"),
        Err(Error::ReceiptSessionDraining)
    ));
    assert_eq!(session.close_request()?, None); // submitted heads must still run
    rtl.publish(session.command_publication()?)?;
    let earlier = session.head_registration()?.unwrap();
    let second = entries[1].2;
    for (case, b, command, local) in entries {
        let head = session.command_head()?.unwrap();
        assert_eq!(head, command);
        let cursor = rtl.consumer(&session)?;
        assert_eq!(cursor, session.command_positions().1);
        let registration = session
            .command_at(cursor)?
            .expect("no record at RTL cursor");
        assert_eq!(registration.record(), &head);
        if case == Late {
            assert!(b.operation > skipped && skipped > retired.operation);
            // Genuine published records with their own authentic registrations.
            // Neither a valid later command nor the later malformed head can
            // start a read, hold an error, or spend the current ring position.
            let pos = cursor;
            for offset in [1, 2] {
                let other = session.command_at(pos + offset)?.unwrap();
                let refused = rtl.descriptor(other.record(), &other, true, &[0; 216])?;
                assert_eq!(
                    refused.disposition, 2,
                    "out-of-order published record admitted"
                );
                assert_eq!(rtl.consumer(&session)?, pos);
                assert!(rtl.request.is_none() && rtl.completion.is_none());
            }
        }
        let mut aux = [0; 216];
        if let Some(rx) = stale {
            ReceiptOffer::drive(&rx, &mut aux);
        }
        if case == Aliased {
            let before = session.command_positions();
            assert_ne!(registration.expected, head);
            // The canonical record would validate, but it isn't what the
            // producer stored. A repaired copy must not start this write.
            let repaired = rtl.descriptor(&registration.expected, &registration, true, &aux)?;
            assert_eq!(repaired.disposition, 2);
            assert_eq!(rtl.decided(&session)?, before.1);
            assert!(rtl.request.is_none() && rtl.completion.is_none());
            let edge = rtl.descriptor(&head, &registration, true, &aux)?;
            assert_eq!(edge.disposition, 2);
            assert_eq!(
                rtl.decided(&session)?,
                before.1 + 1,
                "stored Invalid missing from admission position"
            );
            assert_eq!(rtl.consumer(&session)?, before.1);
            // Its stored bytes alias a retired command. Even with the correct
            // position, a held rejection is not a start for this registration.
            assert!(rtl
                .observe_start(&mut session, &registration.expected, &edge)
                .is_err());
            assert_eq!(edge.read, None);
            assert_eq!(rtl.request, None);
            assert_eq!(edge.sampled[32] & 4, 0);
            assert_eq!(ctl(&rtl.offer), 1);
            assert_eq!(rtl.offer[32] & 7, 6);
            assert_eq!(session.command_positions(), before);
            assert!(matches!(
                session.post_receipt(&b, &local),
                Err(Error::ReceiptNotAdmitted)
            ));
            // Change the identity pins to an earlier valid registration while
            // stalled. The error must retain its captured owner.
            let held = rtl.completion.expect("missing rejected-head record");
            let busy = rtl.descriptor(&earlier.expected, &earlier, true, &aux)?;
            assert_eq!(busy.disposition, 0);
            assert_eq!(rtl.request, None);
            assert_eq!(rtl.completion, Some(held));
            assert_eq!(
                rtl.consumer(&session)?,
                before.1,
                "held error consumed head before take"
            );
            let wire = rtl.receive(&mut session, &b)?;
            assert_eq!(rtl.consumer(&session)?, session.command_positions().1);
            assert_eq!(session.command_positions(), (before.0, before.1 + 1));
            assert_eq!(
                rtl.decided(&session)?,
                before.1 + 1,
                "Invalid take counted the decision twice"
            );
            let completion = session.poll_completion()?.unwrap();
            rtl.return_completions(&session)?;
            assert_eq!(completion.record(), &wire);
            assert_eq!(completion.binding, b);
            assert_eq!(completion.status, JoinStatus::Invalid);
            assert_eq!(*completion.digest(), [0; 32]);
            assert!(session.poll_completion()?.is_none());
            assert!(session.post_receipt(&b, &local).is_err());
            rtl.expect_stale(&head, &registration)?; // a pre-admission Invalid also spent the owner ID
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
                assert_eq!(edge.read, None);
                assert_eq!(rtl.request, None);
                assert_eq!(edge.sampled[32] & 4, 0);
                assert_eq!(ctl(&rtl.offer), 4);
                assert!(rtl.completion.is_none());
                assert!(matches!(
                    rtl.observe_start(&mut session, &head, &edge),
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
        // RTL admission alone is insufficient: until the file session observes
        // that edge, even a correctly addressed read must fail.
        let base = u64::from_le_bytes(command[24..32].try_into().unwrap());
        assert!(matches!(
            session.read_staging_beat(tag(&b), base),
            Err(Error::ReceiptNotAdmitted)
        ));
        if case == Late {
            // Both are legal positions in the published window, but neither
            // acknowledges exactly this start. Inject only the low read word.
            for (wrong, expected_no_progress) in [(cursor, true), (cursor + 2, false)] {
                let result = session.observe_rtl_start(
                    &head,
                    ctl(&admitted.before),
                    &admitted.sampled,
                    admitted.after_control,
                    |owner, addr| {
                        let word = rtl.read_word(owner, addr)?;
                        Ok(if addr == 0x10c { wrong as u32 } else { word })
                    },
                );
                if expected_no_progress {
                    assert!(matches!(result, Err(Error::ReceiptNotAdmitted)));
                } else {
                    assert!(matches!(result, Err(Error::InvalidJoinTransfer)));
                }
                assert_eq!(session.command_positions().1, cursor);
            }
        }
        rtl.observe_start(&mut session, &head, &admitted)?;
        assert_eq!(rtl.consumer(&session)?, session.command_positions().1);
        if case == Abort {
            // last submitted head is in flight, its image is still needed
            let id = session
                .close_request()?
                .expect("host did not flush command queue");
            assert_eq!(id, b.session);
            assert_eq!(session.release_request()?, None);
            let read = rtl.request.expect("no outstanding read offer");
            assert!(!rtl.close_admission(id.get() ^ 1)?);
            assert!(!rtl.release(id.get())?);
            assert!(rtl.close_admission(id.get())?);
            session.observe_close(id)?;
            assert_eq!(rtl.request, Some(read), "close cancelled the pending read");
            assert!(!rtl.arm(fresh.get())?);
            assert!(!rtl.release(id.get())?);
        }
        for wrong in [base - 32, base + 1, base + 4096, u64::MAX] {
            assert!(matches!(
                session.read_staging_beat(tag(&b), wrong),
                Err(Error::InvalidOffset)
            ));
        }
        if case == Late {
            let next = session.head_registration()?.unwrap();
            let busy = rtl.descriptor(&second, &next, true, &[0; 216])?;
            assert_eq!(busy.disposition, 0);
            assert_eq!(busy.sampled[32] & 4, 0);
            assert_eq!(ctl(&rtl.offer), 2);
        }
        session.post_receipt(&b, &local)?;
        let rx = session.receipt_head()?.unwrap();
        let mut pins = [0; 216];
        rx.drive(&mut pins);
        assert_eq!(rtl.receipt_cursor(&session)?, rx.position);
        if case == Late {
            let (owner, end) = session.receipt_publication()?;
            let offer = Some((rx, session.matches_receipt_head(&rx)?));
            // Genuine, admitted, and persisted: none of that commits its position.
            let unseen = rtl.receipt(&session, rx, &pins)?;
            assert!(!unseen.receipt_taken, "unpublished receipt taken");
            assert!(rtl.register_word(owner.get(), 0x90, 15, end as u32)?);
            let low = rtl.receipt(&session, rx, &pins)?;
            assert!(!low.receipt_taken, "low alone published receipt");
            assert!(!rtl.register_word(owner.get() ^ 1, 0x94, 15, 0)?);
            let commit = rtl.control_receipt(
                Some((owner.get(), 0x94, 15, (end >> 32) as u32)),
                offer,
                false,
                &pins,
            )?;
            assert_eq!(commit.disposition, 32);
            assert!(!commit.receipt_taken, "commit raced receipt delivery");
        } else {
            rtl.publish_receipts(&session)?;
        }
        if matches!(case, Early | Damaged) {
            // No data-valid: an unrelated partial word and LAST must not count.
            let mut stalled = pins;
            stalled[0] = 77;
            stalled[32] = 16 | 32;
            let edge = rtl.receipt(&session, rx, &stalled)?;
            // Keep the genuine file head asserted for a second clock before
            // accounting the first take. RTL may only acknowledge it once.
            let repeat = rtl.receipt(&session, rx, &[0; 216])?;
            assert_eq!(repeat.sampled[151] & 16, 0); // device already spent this position
            assert!(
                !repeat.receipt_taken,
                "duplicate early receipt acknowledged"
            );
            session.observe_rtl_receipt(
                &b,
                rx.position,
                &edge.before,
                &edge.sampled,
                edge.receipt_taken,
            )?;
            assert_eq!(ctl(&rtl.offer), 2);
        }
        let frame_hash = rtl.frame(&session, &b, base, case, delayed.take())?;
        match case {
            Late | Abort => {
                assert_eq!(ctl(&rtl.offer), 0, "digest alone must not settle Join");
                // Exact receipt on the auxiliary bus used to settle the Join
                // without the file FIFO head ever transferring.
                let raw = rtl.memory(false, None, &pins)?;
                assert_eq!(ctl(&rtl.offer), 0, "raw auxiliary receipt settled Join");
                assert!(!raw.receipt_taken && raw.sampled[151] & 16 == 0);
                let alias = ReceiptOffer {
                    position: rx.position + 64,
                    ..rx
                };
                let rejected = rtl.receipt(&session, alias, &pins)?;
                assert!(!rejected.receipt_taken && rejected.sampled[151] & 16 == 0);
                // Even a faulty positive file-head confirmation cannot spend a
                // different ring lap. All receipt bytes here are authentic.
                let other_lap = rtl.control_receipt(None, Some((alias, true)), false, &pins)?;
                assert!(!other_lap.receipt_taken && !other_lap.receipt_discarded);
                assert_eq!(rtl.receipt_cursor(&session)?, rx.position);
                assert_eq!(session.receipt_head()?, Some(rx));
                // Change only one bit in each wire field, retaining the same frame and command.
                for bit in [0, 64, 128, 192, 256, 511] {
                    let mut other = rx;
                    other.record[bit / 8] ^= 1 << (bit % 8);
                    let mut wrong = [0; 216];
                    other.drive(&mut wrong);
                    let rejected = rtl.receipt(&session, other, &wrong)?;
                    assert!(!rejected.receipt_taken && rejected.sampled[151] & 16 == 0);
                    // Fault-inject the file-side confirmation. The verifier
                    // must still compare the complete captured record itself.
                    let foreign =
                        rtl.control_receipt(None, Some((other, true)), false, &[0; 216])?;
                    // The receipt bank can reject a foreign session before
                    // the verifier; ticket, binding and digest reach it.
                    if bit >= 128 {
                        assert_ne!(foreign.sampled[151] & 16, 0);
                    }
                    assert!(!foreign.receipt_discarded);
                    assert!(!foreign.receipt_taken);
                    assert_eq!(ctl(&rtl.offer), 0, "foreign receipt bit {bit}");
                }
                let mut invalid = pins;
                invalid[151] &= !16;
                rtl.tick(&invalid)?;
                assert_eq!(ctl(&rtl.offer), 0, "receipt-valid required");
                if case == Late {
                    let edge = rtl.receipt(&session, rx, &[0; 216])?;
                    session.observe_rtl_receipt(
                        &b,
                        rx.position,
                        &edge.before,
                        &edge.sampled,
                        edge.receipt_taken,
                    )?;
                    assert_eq!(ctl(&rtl.offer), 9);
                } else {
                    // Receipt competes on the actual trigger edge after close.
                    let edge = rtl.abort(&mut session, &b, Some(rx))?;
                    assert_ne!(edge.sampled[151] & 16, 0);
                    assert!(!edge.receipt_taken);
                    assert_ne!(edge.sampled[215] & 32, 0);
                    assert!(matches!(
                        session.observe_rtl_receipt(
                            &b,
                            rx.position,
                            &edge.before,
                            &edge.sampled,
                            edge.receipt_taken
                        ),
                        Err(Error::InvalidReceiptTransfer)
                    ));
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
                assert_eq!(rtl.offer[..32], frame_hash);
            }
        }
        if matches!(case, Abort | Short) {
            assert!(session.stale_receipt_head()?.is_none());
            let early_drop = rtl.control_receipt(None, Some((rx, true)), true, &[0; 216])?;
            assert!(
                !early_drop.receipt_taken && !early_drop.receipt_discarded,
                "discard before terminal transfer"
            );
        }
        let held = rtl.offer;
        rtl.tick(&pins)?;
        assert_eq!(rtl.offer, held, "late receipt changed held result");
        if case == Abort {
            assert!(
                !rtl.release(b.session.get())?,
                "held result was treated as drained"
            );
            assert_eq!(rtl.offer, held);
        }
        let record = rtl.receive(&mut session, &b)?;
        assert!(matches!(
            session.read_staging_beat(tag(&b), base),
            Err(Error::ReceiptBindingMismatch)
        ));
        if case == Abort {
            assert_eq!(
                session.release_request()?,
                None,
                "unread completion permitted release"
            );
            assert!(!rtl.arm(fresh.get())?);
        }
        let completion = session.poll_completion()?.unwrap();
        rtl.return_completions(&session)?;
        assert_eq!(completion.record(), &record);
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
        if case == Abort {
            assert_eq!(
                session.release_request()?,
                None,
                "queued receipt permitted release"
            );
        }
        if matches!(case, Abort | Short) {
            if case == Abort {
                assert!(
                    !rtl.release(b.session.get())?,
                    "published stale receipt allowed release"
                );
            }
            assert_eq!(rtl.receipt_cursor(&session)?, rx.position);
            let stale = session
                .stale_receipt_head()?
                .expect("expected retired receipt");
            assert_eq!(rx, stale);
            let edge = rtl.control_receipt(
                None,
                Some((stale, session.matches_receipt_head(&stale)?)),
                true,
                &[0; 216],
            )?;
            assert!(!edge.receipt_taken && edge.sampled[151] & 16 == 0 && rtl.completion.is_none());
            session.observe_rtl_discard(&rx, edge.receipt_discarded)?;
            let again = rtl.control_receipt(None, Some((rx, true)), true, &[0; 216])?;
            assert!(!again.receipt_taken && !again.receipt_discarded);
        }
        assert_eq!(rtl.receipt_cursor(&session)?, rx.position + 1);
        assert_eq!(session.receipt_positions().consumer, rx.position + 1);
        assert!(session.poll_completion()?.is_none());
        rtl.expect_stale(&head, &registration)?;
        if case != Late {
            rtl.expect_stale(&earlier.expected, &earlier)?;
        }
        stale = Some(rx);
        placements.push(b.placement);
    }
    assert!(session.head_registration()?.is_none());
    let mut session = *session
        .try_finish()
        .err()
        .ok_or_else(|| io::Error::other("returned writer before release"))?;
    let release = session.release_request()?.expect("queues did not drain");
    assert!(!rtl.release(release.get() ^ 1)?);
    assert!(!rtl.arm(fresh.get())?);
    assert!(rtl.release(release.get())?);
    session.observe_release(release)?;
    assert!(!rtl.release(release.get())?);
    assert!(!rtl.arm(release.get())?);
    let writer = session
        .try_finish()
        .ok()
        .ok_or_else(|| io::Error::other("released session kept writer"))?;
    let mut next = writer.receipt_session(fresh)?;
    let p = next.prepare(key, b"same writer after clean release")?;
    let binding = p.binding();
    assert_eq!(binding.operation, NonZeroU64::MIN);
    let write = p.submit();
    let command = write.command();
    let local = write.persist()?;
    rtl.expect_stale(&earlier.expected, &earlier)?; // released, not yet armed
    assert!(rtl.arm(fresh.get())?);
    assert_eq!(rtl.published, 0);
    assert_eq!(rtl.decided(&next)?, 0);
    rtl.publish(next.command_publication()?)?;
    rtl.expect_stale(&earlier.expected, &earlier)?;
    let admitted = rtl.descriptor(
        &command,
        &next.head_registration()?.unwrap(),
        true,
        &[0; 216],
    )?;
    assert_eq!(admitted.disposition, 1);
    rtl.observe_start(&mut next, &command, &admitted)?;
    finish_hash(&mut rtl, &mut next, &binding, &command, &local)?;
    // Close with a good result still held, and isolate the unread-completion
    // check: the matching receipt has already been consumed in this session.
    next.begin_drain()?;
    let closing = next.close_request()?.unwrap();
    assert!(rtl.close_admission(closing.get())?);
    next.observe_close(closing)?;
    assert_eq!(rtl.consumer(&next)?, 1); // readable during drain; result still held
    assert_eq!(
        rtl.read_word(release, 0x58).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(matches!(
        next.command_publication(),
        Err(Error::ReceiptSessionDraining)
    ));
    let record = rtl.receive(&mut next, &binding)?;
    assert_eq!(
        next.release_request()?,
        None,
        "unpolled success released writer"
    );
    assert!(
        !rtl.release(closing.get())?,
        "unread completion permitted release"
    );
    let done = next.poll_completion()?.unwrap();
    assert!(
        !rtl.release(closing.get())?,
        "poll alone returned device credit"
    );
    rtl.return_completions(&next)?;
    assert_eq!(done.binding, binding);
    assert_eq!(done.status, JoinStatus::StableLocal);
    assert_eq!(done.record(), &record);
    let id2 = next.release_request()?.unwrap();
    assert!(rtl.release(id2.get())?);
    next.observe_release(id2)?;
    let positions = rtl.published;
    assert!(
        !rtl.arm(release.get())?,
        "reopened the first released session"
    );
    assert!(!rtl.arm(id2.get())?, "reopened the second released session");
    assert_eq!(
        rtl.published, positions,
        "refused arm reset the command ring"
    );
    assert!(rtl.request.is_none() && rtl.completion.is_none());
    assert_eq!(
        rtl.read_word(id2, 0x58).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(matches!(
        rtl.consumer(&next),
        Err(Error::ReceiptSessionDraining)
    ));
    let writer = next
        .try_finish()
        .ok()
        .ok_or_else(|| io::Error::other("second writer not drained"))?;
    // Refusal must not poison the slot or require a reset for the next legal
    // handoff. The unchanged media is still owned by this same writer.
    let third = NonZeroU64::new(id2.get() + 1).unwrap();
    let mut next = writer.receipt_session(third)?;
    assert!(rtl.arm(third.get())?);
    assert_eq!(rtl.consumer(&next)?, 0);
    next.begin_drain()?;
    assert_eq!(next.close_request()?, Some(third));
    assert!(rtl.close_admission(third.get())?);
    next.observe_close(third)?;
    assert_eq!(next.release_request()?, Some(third));
    assert!(rtl.release(third.get())?);
    next.observe_release(third)?;
    drop(
        next.try_finish()
            .ok()
            .expect("third session released writer"),
    );
    let reopened = MemberReader::open(&path, id)?;
    assert_eq!(
        reopened.read_frame(&retired.placement)?,
        b"retired staging image"
    );
    for p in placements {
        assert_eq!(reopened.read_frame(&p)?, data);
    }
    assert_eq!(
        reopened.read_frame(&binding.placement)?,
        b"same writer after clean release"
    );
    // Nothing remains outstanding. Only quarantine can prevent a new arm.
    let successor = third.get() + 1;
    rtl.edge(b"X".to_vec())?;
    assert!(!rtl.arm(successor)?, "armed on reserved lifecycle");
    assert!(!rtl.arm(successor)?, "armed after sampled lifecycle fault");
    let mut reset = [0; 216];
    reset[32] = 8;
    rtl.tick(&reset)?;
    assert!(rtl.arm(successor)?, "reset failed to clear quarantine");
    rtl.close()?;
    if handoff_only {
        println!("Eight placements reopened across clean handoffs; lifecycle upset fenced rearm until reset");
        return Ok(());
    }
    pool::recovery(sim, id)?;
    let mut drain = Rtl::open(sim)?;
    drain_retired_read(&mut drain, id, key)?;
    drain.close()?;
    for loss in [
        Loss::CorruptStable,
        Loss::ResetStable,
        Loss::ResetInvalid,
        Loss::LostProducerRead,
        Loss::WrongProducer,
    ] {
        // Independent fixtures, not a claimed recovery of the quarantined session.
        let mut separate = Rtl::open(sim)?;
        lost_completion(&mut separate, id, key, loss)?;
        separate.close()?;
    }
    println!(
        "Clean release waited for the aborted read's tagged return; eight handover placements reopened without resetting the slot"
    );
    Ok(())
}
