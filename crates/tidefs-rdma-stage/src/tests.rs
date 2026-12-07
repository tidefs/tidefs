// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use rcgen::{CertificateParams, KeyPair};
use rustls::{pki_types::PrivatePkcs8KeyDer, RootCertStore};
use std::{cell::RefCell, rc::Rc};
use tidefs_canonical_frame::{encode_into, DatasetId};
use tidefs_delegation_rpc::{Access, BoundView, GrantOffer, Recall, Scope};
use tidefs_local_member::{LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};
const DATA: DatasetId = DatasetId([2; 16]);
const PAYLOAD: &[u8] = b"logical frame from an applied volume";
fn nz(i: u64) -> NonZeroU64 {
    NonZeroU64::new(i).unwrap()
}
pub(super) struct Fixture {
    _dir: tempfile::TempDir,
    pub(super) reader: MemberReader,
    holder: Holder,
    recall: Recall,
    pub(super) bytes: [u8; FRAME_BYTES],
}
impl Fixture {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member");
        let member = MemberIdentity {
            pool: [7; 16],
            member: [1; 16],
        };
        let mut pool = LocalPool::create_new(
            &path,
            member,
            2 * LABEL_AREA_BYTES + 48 * FRAME_BYTES as u64,
        )
        .unwrap();
        pool.create_volume(DATA, FRAME_BYTES as u64).unwrap();
        pool.write_volume(DATA, 0, PAYLOAD).unwrap();
        drop(pool);
        let reader = MemberReader::open(&path, member).unwrap();
        let view = reader.recover_pool(0).unwrap();
        let map = view.volume_projection(DATA).unwrap();
        let expected = map.chunk(0).unwrap().unwrap().reference();
        let mut bytes = [0; FRAME_BYTES];
        let data = map.chunk(0).unwrap().unwrap().read_verified().unwrap();
        assert_eq!(
            encode_into(expected.key, &data, &mut bytes).unwrap(),
            expected
        );
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec!["localhost".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let scope = Scope {
            pool: member.pool,
            dataset: DATA.0,
            holder: [4; 16],
            incarnation: nz(1),
        };
        let holder = Holder::start(
            dir.path(),
            scope,
            RootCertStore::empty(),
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
        let grant = GrantOffer {
            scope,
            serial: nz(4),
            mode: Access::Read,
            view: BoundView {
                applied_index: nz(8),
                root_digest: map.digest(),
            },
        };
        holder.offer(grant).unwrap();
        Self {
            _dir: dir,
            reader,
            holder,
            recall: Recall {
                scope,
                grant: grant.serial,
                term: nz(1),
                config: nz(1),
                correlation: nz(9),
            },
            bytes,
        }
    }
}
// Software fault injection only. The test scripts *what the CQ reports*, not
// kernel/NIC behavior. Production Lane accepts no user-supplied CQE or Port.
struct Script {
    staged: [u8; FRAME_BYTES],
    event: Option<Completion>,
    quarantined: bool,
    posts: Vec<u64>,
    fail_post: bool,
    fail_poll: bool,
    fail_flush: bool,
    copies: usize,
}
struct ScriptPort(Rc<RefCell<Script>>);
impl Port for ScriptPort {
    fn qp(&self) -> u32 {
        19
    }
    fn post(&mut self, id: u64, src: Option<&[u8; FRAME_BYTES]>) -> io::Result<()> {
        let mut s = self.0.borrow_mut();
        s.posts.push(id);
        if let Some(b) = src {
            s.staged = *b
        }
        if s.fail_post {
            Err(io::Error::other("ambiguous post"))
        } else {
            Ok(())
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.0.borrow().fail_flush {
            Err(io::Error::other("failed QP transition"))
        } else {
            Ok(())
        }
    }
    fn poll(&mut self) -> io::Result<Option<Completion>> {
        let mut s = self.0.borrow_mut();
        if s.fail_poll {
            Err(io::Error::other("CQ failure"))
        } else {
            Ok(s.event.take())
        }
    }
    fn copy(&self, out: &mut [u8; FRAME_BYTES]) {
        let mut s = self.0.borrow_mut();
        s.copies += 1;
        *out = s.staged
    }
    fn quarantine(&mut self) {
        self.0.borrow_mut().quarantined = true
    }
}
fn script<'a>(staged: [u8; FRAME_BYTES]) -> (Lane<'a>, Rc<RefCell<Script>>) {
    let s = Rc::new(RefCell::new(Script {
        staged,
        event: None,
        quarantined: false,
        posts: vec![],
        fail_post: false,
        fail_poll: false,
        fail_flush: false,
        copies: 0,
    }));
    (Lane::new(Box::new(ScriptPort(s.clone()))), s)
}
fn recv(id: u64) -> Completion {
    Completion {
        id,
        qp: 19,
        kind: CompletionKind::Success(Op::Recv),
        len: FRAME_BYTES as u32,
    }
}
#[test]
fn member_receive_cannot_report_success_without_a_destination() {
    let f = Fixture::new();
    let recovered = f.reader.recover_pool(0).unwrap();
    let map = recovered.volume_projection(DATA).unwrap();
    let (mut lane, state) = script(f.bytes);
    lane.recv(&f.holder, f.recall.grant, &map, 0).unwrap();
    state.borrow_mut().event = Some(recv(1));
    assert!(matches!(
        lane.poll_with(None, |_| Ok(())),
        Err(Error::Read(CacheReadError::WrongView))
    ));
    assert!(f.holder.recall(&f.recall).unwrap().is_some());
}

#[test]
fn recall_before_post_releases_unsubmitted_pin_without_touching_provider() {
    for send in [false, true] {
        let f = Fixture::new();
        let recovered = f.reader.recover_pool(0).unwrap();
        let map = recovered.volume_projection(DATA).unwrap();
        let (mut lane, state) = script(f.bytes);
        let frame = FrameUse::begin(&f.holder, f.recall.grant, &map, 0).unwrap();
        assert!(f.holder.recall(&f.recall).unwrap().is_none());
        let src = send.then_some(&f.bytes);
        assert!(matches!(
            lane.post(frame, src),
            Err(Error::Read(CacheReadError::Gate(_)))
        ));
        assert!(state.borrow().posts.is_empty());
        assert!(!state.borrow().quarantined);
        assert!(f.holder.recall(&f.recall).unwrap().is_some());
    }
}
#[test]
fn completion_is_not_permission_to_publish_after_recall() {
    let f = Fixture::new();
    let view = f.reader.recover_pool(0).unwrap();
    let map = view.volume_projection(DATA).unwrap();
    let (mut lane, s) = script(f.bytes);
    let mut dst = vec![0xaa; map.chunk(0).unwrap().unwrap().reference().payload_len as usize];
    let grant = f.recall.grant;
    lane.recv(&f.holder, grant, &map, 0).unwrap();
    assert!(matches!(
        lane.recv(&f.holder, grant, &map, 0),
        Err(Error::Busy)
    ));
    assert_eq!(lane.poll(&mut dst).unwrap(), Progress::Pending);
    assert_eq!(&s.borrow().posts, &[1]);
    s.borrow_mut().event = Some(recv(1));
    assert_eq!(lane.poll(&mut dst).unwrap(), Progress::Published);
    assert_eq!(&dst[..PAYLOAD.len()], PAYLOAD);
    dst.fill(0xaa);
    lane.recv(&f.holder, grant, &map, 0).unwrap();
    s.borrow_mut().staged[64] ^= 1;
    s.borrow_mut().event = Some(recv(2));
    assert!(matches!(
        lane.poll(&mut dst),
        Err(Error::Read(CacheReadError::InvalidFrame))
    ));
    assert!(dst.iter().all(|b| *b == 0xaa));
    s.borrow_mut().staged = f.bytes;
    lane.recv(&f.holder, grant, &map, 0).unwrap();
    assert!(f.holder.recall(&f.recall).unwrap().is_none());
    assert_eq!(lane.poll(&mut dst).unwrap(), Progress::Pending);
    assert!(f.holder.recall(&f.recall).unwrap().is_none());
    s.borrow_mut().event = Some(recv(3));
    assert!(matches!(
        lane.poll(&mut dst),
        Err(Error::Read(CacheReadError::Gate(_)))
    ));
    assert!(dst.iter().all(|b| *b == 0xaa));
    assert!(f.holder.recall(&f.recall).unwrap().is_some());
    assert!(!s.borrow().quarantined);
    assert!(lane.recv(&f.holder, grant, &map, 0).is_err());
}
#[test]
fn expired_send_wait_resumes_only_the_original_work() {
    use std::time::{Duration, Instant};
    for wrong_id in [false, true] {
        let f = Fixture::new();
        let view = f.reader.recover_pool(0).unwrap();
        let map = view.volume_projection(DATA).unwrap();
        let (mut lane, state) = script(f.bytes);
        lane.send(&f.holder, f.recall.grant, &map, 0, &f.bytes)
            .unwrap();
        let mut flight = peer::PeerFlight::scripted(lane);
        assert_eq!(
            flight
                .wait_send_until(Instant::now() + Duration::from_millis(2))
                .unwrap_err()
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(f.holder.recall(&f.recall).unwrap().is_none());
        let send_wc = |id| Completion {
            kind: CompletionKind::Success(Op::Send),
            len: 0,
            ..recv(id)
        };
        state.borrow_mut().event = Some(send_wc(if wrong_id { 2 } else { 1 }));
        let wait = flight.wait_send_until(Instant::now() + Duration::from_secs(1));
        if wrong_id {
            assert!(wait.is_err());
            // A later matching report cannot rescue a quarantined queue.
            state.borrow_mut().event = Some(send_wc(1));
            assert!(flight
                .wait_send_until(Instant::now() + Duration::from_secs(1))
                .is_err());
        } else {
            wait.unwrap();
        }
        assert_eq!(f.holder.recall(&f.recall).unwrap().is_some(), !wrong_id);
        drop(flight);
        let state = state.borrow();
        assert_eq!(state.posts, [1]);
        assert_eq!(state.quarantined, wrong_id);
        assert_eq!(state.copies, 0);
    }
}
#[test]
fn ambiguous_work_leaves_both_mr_and_grant_quarantined() {
    for fault in [
        "stale-id",
        "foreign-qp",
        "oversize",
        "wrong-op",
        "failed-wc",
        "post",
        "poll",
        "drop",
    ] {
        let f = Fixture::new();
        let view = f.reader.recover_pool(0).unwrap();
        let map = view.volume_projection(DATA).unwrap();
        let (mut lane, s) = script(f.bytes);
        lane.send(&f.holder, f.recall.grant, &map, 0, &f.bytes)
            .unwrap();
        s.borrow_mut().event = Some(Completion {
            kind: CompletionKind::Success(Op::Send),
            len: 0,
            ..recv(1)
        });
        assert_eq!(lane.poll(&mut []).unwrap(), Progress::Sent);
        s.borrow_mut().fail_post = fault == "post";
        let res = lane.recv(&f.holder, f.recall.grant, &map, 0);
        assert_eq!(res.is_err(), fault == "post");
        assert!(f.holder.recall(&f.recall).unwrap().is_none());
        let mut c = recv(2);
        match fault {
            "stale-id" => c.id = 1,
            "foreign-qp" => c.qp += 1,
            "oversize" => c.len += 1,
            "wrong-op" => c.kind = CompletionKind::Success(Op::Send),
            "failed-wc" => c.kind = CompletionKind::Invalid,
            "poll" => s.borrow_mut().fail_poll = true,
            _ => (),
        };
        s.borrow_mut().event = Some(c);
        if fault != "drop" {
            assert!(lane.poll(&mut []).is_err());
            assert!(matches!(lane.poll(&mut []), Err(Error::Quarantined)));
        }
        drop(lane);
        assert!(s.borrow().quarantined, "{fault}");
        assert_eq!(s.borrow().copies, 0);
        assert!(f.holder.recall(&f.recall).unwrap().is_none(), "{fault}");
    }
}

#[cfg(all(feature = "verbs", target_os = "linux"))]
#[test]
#[ignore = "Linux RXE with a zero memlock limit and no CAP_IPC_LOCK; run alone"]
fn rxe_reports_memory_registration_denial_without_consuming_slots() {
    // More than the process's sixteen slots: failing idle setup must have
    // returned every slot after successful provider cleanup.
    for _ in 0..17 {
        let error = Lane::local_pair()
            .err()
            .expect("memory registration succeeded");
        assert_eq!(
            error.raw_os_error(),
            Some(1),
            "expected Linux EPERM, got {error}"
        );
    }
}

#[cfg(feature = "verbs")]
#[test]
#[ignore = "requires active RC provider, port 1, local QP loopback; a missing device is a test FAILURE"]
fn native_provider_transfers_frame_and_recall_waits_for_matching_receive() {
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let view = f.reader.recover_pool(0).unwrap();
    let map = view.volume_projection(DATA).unwrap();
    let mut dst = vec![0xaa; map.chunk(0).unwrap().unwrap().reference().payload_len as usize];
    let (mut tx, mut rx) =
        Lane::local_pair().expect("active native RC provider required (no fallback)");
    for recall in [false, true] {
        dst.fill(0xaa);
        rx.recv(&f.holder, f.recall.grant, &map, 0).unwrap();
        tx.send(&f.holder, f.recall.grant, &map, 0, &f.bytes)
            .unwrap();
        if recall {
            assert!(f.holder.recall(&f.recall).unwrap().is_none());
        }
        let end = Instant::now() + Duration::from_secs(3);
        let (mut sent, mut got) = (false, false);
        while !(sent && got) {
            assert!(Instant::now() < end, "native CQ timeout");
            if !sent {
                sent = tx.poll(&mut []).unwrap() == Progress::Sent
            }
            if !got {
                match rx.poll(&mut dst) {
                    Ok(Progress::Pending) => (),
                    Ok(Progress::Published) if !recall => got = true,
                    Err(Error::Read(CacheReadError::Gate(_))) if recall => got = true,
                    r => panic!("unexpected receive {r:?}"),
                }
            }
            std::thread::yield_now();
        }
        if recall {
            assert!(dst.iter().all(|b| *b == 0xaa));
            assert!(f.holder.recall(&f.recall).unwrap().is_some());
        } else {
            assert_eq!(&dst[..PAYLOAD.len()], PAYLOAD);
        }
    }
}

#[test]
fn discarded_receive_requires_attributed_terminal_completion_and_never_copies() {
    use peer::{DiscardedReceive, PeerFlight};
    for case in [
        "flush",
        "completed",
        "wrong-id",
        "wrong-qp",
        "wrong-op",
        "oversize",
        "other-error",
        "cq-error",
        "transition-error",
        "drop",
        "unsolicited-flush",
    ] {
        let f = Fixture::new();
        let view = f.reader.recover_pool(0).unwrap();
        let map = view.volume_projection(DATA).unwrap();
        let (mut lane, state) = script(f.bytes);
        lane.recv(&f.holder, f.recall.grant, &map, 0).unwrap();
        assert!(f.holder.recall(&f.recall).unwrap().is_none());
        let mut c = recv(1);
        c.kind = CompletionKind::Flushed;
        let mut rx = PeerFlight::scripted(lane);
        if case == "unsolicited-flush" {
            state.borrow_mut().event = Some(c);
            assert!(matches!(rx.poll(&mut []), Err(Error::UnexpectedCompletion)));
        } else if case == "transition-error" {
            state.borrow_mut().fail_flush = true;
            assert!(rx.discard_receive().is_err());
        } else {
            let mut d = rx.discard_receive().unwrap();
            assert_eq!(d.poll().unwrap(), None);
            assert!(f.holder.recall(&f.recall).unwrap().is_none());
            match case {
                "completed" => c.kind = CompletionKind::Success(Op::Recv),
                "wrong-id" => c.id += 1,
                "wrong-qp" => c.qp += 1,
                "wrong-op" => c.kind = CompletionKind::Success(Op::Send),
                "oversize" => {
                    c.kind = CompletionKind::Success(Op::Recv);
                    c.len = FRAME_BYTES as u32 + 1
                }
                "other-error" => c.kind = CompletionKind::Invalid,
                "cq-error" => state.borrow_mut().fail_poll = true,
                _ => (),
            };
            if case != "drop" {
                state.borrow_mut().event = Some(c);
                let outcome = d.poll();
                match case {
                    "flush" => assert_eq!(outcome.unwrap(), Some(DiscardedReceive::Flushed)),
                    "completed" => {
                        assert_eq!(outcome.unwrap(), Some(DiscardedReceive::AlreadyCompleted))
                    }
                    _ => assert!(outcome.is_err()),
                };
                assert!(d.poll().is_err());
            }
        }
        let ok = matches!(case, "flush" | "completed");
        assert_eq!(f.holder.recall(&f.recall).unwrap().is_some(), ok, "{case}");
        assert_eq!(state.borrow().copies, 0);
        assert_eq!(state.borrow().quarantined, !ok, "{case}");
    }
}
