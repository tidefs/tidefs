// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#![cfg(unix)]
use std::fs::{File, OpenOptions};
use std::num::NonZeroU64;
use std::os::unix::fs::FileExt;
use tidefs_canonical_frame::{
    DatasetId, FrameError, FrameKey, Kind, ObjectId, FRAME_BYTES, HEADER_BYTES, MAX_PAYLOAD,
};
use tidefs_local_member::{
    Error, FreshMember, JoinStatus, MemberIdentity, MemberReader, VerifyInput, VerifyOffer,
    WriteBinding, LABEL_AREA_BYTES,
};

// Host-side tests use sampled pins. The file Join replay below the same API
// obtains them from a scheduled VerifyIO exchange, not this stand-in.
fn deliver(
    s: &mut tidefs_local_member::ReceiptSession,
    b: &WriteBinding,
    receipt: &tidefs_local_member::LocalReceipt,
) -> [u8; 64] {
    s.post_receipt(b, receipt).unwrap();
    let head = s.receipt_head().unwrap().unwrap();
    let mut bus = [0; 216];
    head.drive(&mut bus);
    let mut offer = [0; 57];
    offer[48] = 2 << 3;
    s.observe_receipt(b, head.position, &offer, &bus).unwrap();
    head.record
}

const BLOCK: u64 = FRAME_BYTES as u64;
const ID: MemberIdentity = MemberIdentity {
    pool: [0x19; 16],
    member: [0xbb; 16],
};
const KEY: FrameKey = FrameKey {
    kind: Kind::Data,
    object: ObjectId([3; 16]),
    version: 13,
    ordinal: 0,
    dataset: DatasetId([5; 16]),
};

// Pack the verifier's least-significant-first output fields independently of
// the reader. Actual taken/held/reset transactions run in the file Join replay.
fn terminal(binding: &WriteBinding, code: u8) -> (VerifyOffer, VerifyInput, VerifyOffer) {
    let mut out = [0; 57];
    if code == 0 {
        out[..32].copy_from_slice(&binding.placement.frame.digest);
    }
    out[32] = code;
    out[48] = if code == 0 { 9 << 3 } else { 1 << 3 };
    for (bit, field) in [
        (259, binding.session.get()),
        (323, binding.operation.get()),
        (391, binding.ticket.get()),
    ] {
        for i in 0..64 {
            out[(bit + i) / 8] |= (((field >> i) & 1) as u8) << ((bit + i) % 8);
        }
    }
    let mut take = [0; 216];
    take[32] = 1;
    let mut idle = [0; 57];
    idle[32] = 6;
    idle[48] = 4 << 3;
    (out, take, idle)
}

#[test]
fn irreconcilable_rtl_receipt_take_fences_without_consuming_the_file_head() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + BLOCK).unwrap();
    let mut session = store.receipt_session(NonZeroU64::MIN).unwrap();
    let p = session.prepare(KEY, b"on disk, not settled").unwrap();
    let b = p.binding();
    let write = p.submit();
    let cmd = write.command();
    let local = write.persist().unwrap();
    session.observe_start(&cmd, 4, &b.join_start(), 2).unwrap();
    session.post_receipt(&b, &local).unwrap();
    let head = session.receipt_head().unwrap().unwrap();
    let mut pending = [0; 57];
    pending[48] = 2 << 3;
    let mut sampled = [0; 216];
    head.drive(&mut sampled);
    // Correct pins without a transfer do not dequeue; a reported transfer
    // with changed bytes is uncertain and cannot be retried as success.
    assert!(matches!(
        session.observe_rtl_receipt(&b, head.position, &pending, &sampled, false),
        Err(Error::InvalidReceiptTransfer)
    ));
    assert_eq!(session.receipt_head().unwrap(), Some(head));
    sampled[211] ^= 1;
    assert!(matches!(
        session.observe_rtl_receipt(&b, head.position, &pending, &sampled, true),
        Err(Error::InvalidReceiptTransfer)
    ));
    assert_eq!(session.receipt_positions().consumer, head.position);
    assert!(matches!(
        session.poll_completion(),
        Err(Error::ReceiptSessionQuarantined)
    ));
    drop(session);
    assert_eq!(
        MemberReader::open(&path, ID)
            .unwrap()
            .read_frame(&b.placement)
            .unwrap(),
        b"on disk, not settled"
    );
}

#[test]
fn receipts_distinguish_equal_frames_and_abandoned_preparations() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 2 * BLOCK).unwrap();
    let epoch = NonZeroU64::new(0x0123_4567_89ab_cdef).unwrap();
    let mut session = store.receipt_session(epoch).unwrap();
    let abandoned = session.prepare(KEY, b"dropped").unwrap().binding();
    let first = session.prepare(KEY, b"same").unwrap();
    let a = first.binding();
    let submitted = first.submit();
    let command_a = submitted.command();
    let first = submitted.persist().unwrap();
    let second = session.prepare(KEY, b"same").unwrap();
    let b = second.binding();
    let submitted = second.submit();
    let command_b = submitted.command();
    let second = submitted.persist().unwrap();
    assert_eq!(a.placement.offset, abandoned.placement.offset);
    assert_ne!(a.handle, abandoned.handle);
    assert_ne!(a.placement.offset, b.placement.offset);
    assert_eq!(a.placement.frame, b.placement.frame);
    assert!(matches!(
        session.post_receipt(&a, &first),
        Err(Error::ReceiptNotAdmitted)
    ));
    assert_eq!(session.command_positions(), (2, 0));
    assert_eq!(session.command_head().unwrap(), Some(command_a));
    assert!(matches!(
        session.resolve_join(&command_b),
        Err(Error::CommandNotAtHead)
    ));
    assert!(matches!(
        session.observe_start(&command_b, 4, &b.join_start(), 2),
        Err(Error::CommandNotAtHead)
    ));
    assert!(matches!(
        session.post_receipt(&a, &first),
        Err(Error::ReceiptNotAdmitted)
    ));
    session
        .observe_start(&command_a, 4, &a.join_start(), 2)
        .unwrap();
    session
        .observe_start(&command_b, 4, &b.join_start(), 2)
        .unwrap();
    let mut rejects = |wrong| {
        assert!(matches!(
            session.post_receipt(&wrong, &first),
            Err(Error::ReceiptBindingMismatch)
        ));
    };
    rejects(abandoned);
    rejects(b);
    // Each substitution below preserves all 512 wire bits. Only the host
    // retains the actual location, both generations and the full reference.
    let mut wrong = a;
    wrong.placement.offset = b.placement.offset;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.identity.member[0] ^= 1;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.identity.pool[0] ^= 1;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.allocation_generation = NonZeroU64::new(2).unwrap();
    rejects(wrong);
    let mut wrong = a;
    wrong.placement_generation = NonZeroU64::new(2).unwrap();
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.frame.key.ordinal += 1;
    rejects(wrong);
    let mut wrong = a;
    wrong.placement.frame.payload_len -= 1;
    rejects(wrong);
    let first_record = deliver(&mut session, &a, &first);
    assert!(matches!(
        session.observe_start(&command_a, 4, &a.join_start(), 2),
        Err(Error::CommandNotAtHead)
    ));
    assert!(matches!(
        session.post_receipt(&a, &first),
        Err(Error::ReceiptUnavailable)
    ));
    let (stable, take, idle) = terminal(&a, 0);
    // Each field can be wrong without changing the others. In particular,
    // another ticket on the same tag is not evidence this write completed.
    for bit in [259, 322, 323, 386, 391, 454] {
        let mut foreign = stable;
        foreign[bit / 8] ^= 1 << (bit % 8);
        assert!(matches!(
            session.observe_take(&a, &foreign, &take, &idle),
            Err(Error::ReceiptBindingMismatch)
        ));
    }
    for bit in [255, 387, 390, 455] {
        let mut invalid = stable;
        invalid[bit / 8] ^= 1 << (bit % 8);
        assert!(matches!(
            session.observe_take(&a, &invalid, &take, &idle),
            Err(Error::InvalidJoinTransfer)
        ));
    }
    session.observe_take(&a, &stable, &take, &idle).unwrap();
    assert_eq!(
        session.poll_completion().unwrap().unwrap().status,
        JoinStatus::StableLocal
    );
    assert!(matches!(
        session.observe_start(&command_a, 4, &a.join_start(), 2),
        Err(Error::InvalidJoinCommand)
    ));
    assert!(matches!(
        session.post_receipt(&a, &first),
        Err(Error::ReceiptBindingMismatch)
    ));
    let second_record = deliver(&mut session, &b, &second);
    assert_ne!(first_record, second_record);
    let (other, take, idle) = terminal(&b, 0);
    session.observe_take(&b, &other, &take, &idle).unwrap();
    assert_eq!(session.poll_completion().unwrap().unwrap().binding, b);
    let mut store = session.try_finish().ok().expect("drained session");
    assert!(matches!(
        store.persist_frame(KEY, b"full"),
        Err(Error::NoSpace)
    ));
    drop(store);
    let reader = MemberReader::open(&path, ID).unwrap();
    for (record, binding) in [(first_record, a), (second_record, b)] {
        assert_eq!(&record[..8], &epoch.get().to_le_bytes());
        assert_eq!(&record[8..16], &binding.operation.get().to_le_bytes());
        assert_eq!(&record[16..24], &binding.ticket.get().to_le_bytes());
        assert_eq!(&record[24..32], &binding.handle.get().to_le_bytes());
        assert_eq!(record[32..], binding.placement.frame.digest);
        assert_eq!(reader.read_frame(&binding.placement).unwrap(), b"same");
    }
}

#[test]
fn join_record_must_name_the_registered_image_before_admission() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 2 * BLOCK).unwrap();
    let mut session = store.receipt_session(NonZeroU64::MIN).unwrap();
    let mut entries = Vec::new();
    for (key, payload) in [
        (KEY, b"alpha".as_slice()),
        (
            FrameKey {
                kind: Kind::Metadata,
                dataset: DatasetId([0xee; 16]),
                ..KEY
            },
            b"metadata".as_slice(),
        ),
    ] {
        let prepared = session.prepare(key, payload).unwrap();
        let b = prepared.binding();
        let submitted = prepared.submit();
        let command = submitted.command();
        entries.push((b, command, submitted.persist().unwrap(), payload));
    }
    let (a, command, receipt, _) = &entries[0];
    let mut redirected = *command;
    redirected[24..32].copy_from_slice(&entries[1].1[24..32]);
    assert!(matches!(
        session.resolve_join(&redirected),
        Err(Error::InvalidJoinCommand)
    ));
    // Even genuine start pins can't turn a changed descriptor into admission.
    for byte in 0..command.len() {
        let mut changed = *command;
        changed[byte] ^= 1;
        assert!(
            matches!(
                session.observe_start(&changed, 4, &a.join_start(), 2),
                Err(Error::InvalidJoinCommand)
            ),
            "byte {byte}"
        );
    }
    for address in [0, u64::MAX, u64::MAX & !4095] {
        redirected[24..32].copy_from_slice(&address.to_le_bytes());
        assert!(matches!(
            session.resolve_join(&redirected),
            Err(Error::InvalidJoinCommand)
        ));
    }
    assert!(matches!(
        session.post_receipt(a, receipt),
        Err(Error::ReceiptNotAdmitted)
    ));
    for (b, command, receipt, payload) in &entries {
        let fetched = session.resolve_join(command).unwrap();
        assert_eq!(
            tidefs_canonical_frame::verify(&b.placement.frame, fetched.image).unwrap(),
            *payload
        );
        let start = fetched.start;
        session.observe_start(command, 4, &start, 2).unwrap();
        assert!(matches!(
            session.resolve_join(command),
            Err(Error::ReceiptUnavailable)
        ));
        deliver(&mut session, b, receipt);
        let (held, take, idle) = terminal(b, 0);
        session.observe_take(b, &held, &take, &idle).unwrap();
    }
    for (b, _, _, _) in &entries {
        assert_eq!(session.poll_completion().unwrap().unwrap().binding, *b);
    }
    drop(session.try_finish().ok().expect("both commands taken"));
    let reopened = MemberReader::open(&path, ID).unwrap();
    for (b, _, _, payload) in entries {
        assert_eq!(reopened.read_frame(&b.placement).unwrap(), payload);
    }
}

#[test]
fn abort_keeps_receipt_credit_until_terminal_and_reuse_rejects_late_events() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 17 * BLOCK).unwrap();
    let mut session = store.receipt_session(NonZeroU64::MIN).unwrap();
    let mut pending = Vec::new();
    for _ in 0..16 {
        let prepared = session.prepare(KEY, b"same").unwrap();
        let binding = prepared.binding();
        let submitted = prepared.submit();
        pending.push((binding, submitted.command(), submitted.persist().unwrap()));
    }
    let (a, command_a, first) = &pending[0];
    let (b, command_b, second) = &pending[1];
    session.request_abort(a).unwrap();
    assert_eq!(
        session.resolve_join(command_a).unwrap().start,
        a.join_start()
    );
    session.request_abort(a).unwrap();
    let (aborted, take, idle) = terminal(a, 7);
    assert!(matches!(
        session.observe_take(a, &aborted, &take, &idle),
        Err(Error::InvalidJoinTransfer)
    ));
    session
        .observe_start(command_a, 4, &a.join_start(), 2)
        .unwrap();
    assert!(matches!(
        session.post_receipt(a, first),
        Err(Error::ReceiptUnavailable)
    ));
    session
        .observe_start(command_b, 4, &b.join_start(), 2)
        .unwrap();
    deliver(&mut session, b, second);
    // Neither handoff nor the request to abort released a credit.
    assert!(matches!(
        session.prepare(KEY, b"same"),
        Err(Error::ReceiptSlotsFull)
    ));
    let (stable, _, _) = terminal(a, 0);
    assert!(matches!(
        session.observe_take(a, &stable, &take, &idle),
        Err(Error::InvalidJoinTransfer)
    ));
    assert!(matches!(
        session.observe_take(b, &aborted, &take, &idle),
        Err(Error::ReceiptBindingMismatch)
    ));
    session.observe_take(a, &aborted, &take, &idle).unwrap();
    assert_eq!(
        session.poll_completion().unwrap().unwrap().status,
        JoinStatus::Aborted
    );
    let next = session.prepare(KEY, b"same").unwrap();
    let c = next.binding();
    let submitted = next.submit();
    let command_c = submitted.command();
    let next = submitted.persist().unwrap();
    // The address and contents are reused, but the retired record cannot select them.
    assert_eq!(command_a[24..32], command_c[24..32]);
    assert!(matches!(
        session.resolve_join(command_a),
        Err(Error::InvalidJoinCommand)
    ));
    assert!(matches!(
        session.observe_start(command_a, 4, &c.join_start(), 2),
        Err(Error::InvalidJoinCommand)
    ));
    assert_eq!(a.placement.frame, c.placement.frame);
    assert_ne!(a.operation, c.operation);
    let (prior, prior_cmd, _) = &pending[2];
    session
        .observe_start(prior_cmd, 4, &prior.join_start(), 2)
        .unwrap();
    let (d, command_d, fourth) = &pending[3];
    session.request_abort(d).unwrap();
    session
        .observe_start(command_d, 4, &d.join_start(), 2)
        .unwrap();
    assert!(matches!(
        session.post_receipt(d, fourth),
        Err(Error::ReceiptUnavailable)
    ));
    // Admission may race the request. The terminal framing error wins, not
    // the requested abort, and no receipt is needed to consume the error.
    let (short, take, idle) = terminal(d, 1);
    session.observe_take(d, &short, &take, &idle).unwrap();
    assert_eq!(
        session.poll_completion().unwrap().unwrap().status,
        JoinStatus::Invalid
    );

    let (e, _, _) = &pending[4];
    let (refused, take, idle) = terminal(e, 6);
    let mut dirty = refused;
    dirty[0] = 1;
    assert!(matches!(
        session.observe_take(e, &dirty, &take, &idle),
        Err(Error::InvalidJoinTransfer)
    ));
    session.observe_take(e, &refused, &take, &idle).unwrap();
    assert_eq!(
        session.poll_completion().unwrap().unwrap().status,
        JoinStatus::Invalid
    );
    for (prior, record, _) in &pending[5..] {
        session
            .observe_start(record, 4, &prior.join_start(), 2)
            .unwrap();
    }
    session
        .observe_start(&command_c, 4, &c.join_start(), 2)
        .unwrap();
    assert!(matches!(
        session.request_abort(a),
        Err(Error::ReceiptBindingMismatch)
    ));
    assert!(matches!(
        session.observe_take(a, &aborted, &take, &idle),
        Err(Error::ReceiptBindingMismatch)
    ));
    assert!(matches!(
        session.post_receipt(&c, first),
        Err(Error::ReceiptBindingMismatch)
    ));
    deliver(&mut session, &c, &next);
}

#[test]
fn matching_invalid_record_cannot_retire_a_well_formed_head() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + BLOCK).unwrap();
    let mut session = store.receipt_session(NonZeroU64::MIN).unwrap();
    let p = session.prepare(KEY, b"correct command").unwrap();
    let b = p.binding();
    p.submit().persist().unwrap();
    let (held, take, idle) = terminal(&b, 6);
    let mut record = [0; 64];
    record[..8].copy_from_slice(&b.session.get().to_le_bytes());
    record[8..16].copy_from_slice(&b.operation.get().to_le_bytes());
    record[16..24].copy_from_slice(&b.ticket.get().to_le_bytes());
    record[24..28].copy_from_slice(&(JoinStatus::Invalid as u32).to_le_bytes());
    // Everything agrees with the alleged transfer except the raw queue head:
    // it is the canonical command, not a stored malformed descriptor.
    assert!(matches!(
        session.observe_record_take(&b, &held, &take, &idle, &record),
        Err(Error::InvalidJoinTransfer)
    ));
    assert_eq!(session.command_positions(), (1, 0));
    assert!(matches!(
        session.poll_completion(),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert_eq!(session.outstanding().collect::<Vec<_>>(), [&b]);
}

#[test]
fn malformed_head_completes_its_own_write_not_the_live_write_named_in_its_bytes() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let store = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 3 * BLOCK).unwrap();
    let mut session = store.receipt_session(NonZeroU64::MIN).unwrap();
    let first = session.prepare(KEY, b"first").unwrap();
    let a = first.binding();
    let first = first.submit();
    let alias = first.command();
    let receipt_a = first.persist().unwrap();
    let second = session.prepare(KEY, b"rejected").unwrap();
    let b = second.binding();
    let canonical_b = second.command();
    let second = second.submit_record(alias);
    let receipt_b = second.persist().unwrap();
    let third = session.prepare(KEY, b"third").unwrap();
    let c = third.binding();
    let third = third.submit();
    let cmd_c = third.command();
    let receipt_c = third.persist().unwrap();

    assert!(!session.reject_invalid_head().unwrap()); // first really owns alias
    session
        .observe_start(&alias, 4, &a.join_start(), 2)
        .unwrap();
    assert_eq!(session.command_head().unwrap(), Some(alias)); // identical bytes, new owner
    assert!(session.resolve_join(&alias).is_err());
    assert!(session
        .observe_start(&canonical_b, 4, &b.join_start(), 2)
        .is_err());
    assert!(session
        .observe_start(&alias, 4, &a.join_start(), 2)
        .is_err());
    assert!(session.resolve_join(&cmd_c).is_err());
    assert!(session.post_receipt(&b, &receipt_b).is_err());
    assert_eq!(session.command_positions(), (3, 1));
    assert!(session.reject_invalid_head().unwrap());
    assert_eq!(session.command_positions(), (3, 2));
    assert_eq!(session.command_head().unwrap(), Some(cmd_c));
    assert!(!session.reject_invalid_head().unwrap());
    assert!(session.post_receipt(&b, &receipt_b).is_err());

    // Delay polling across the next admission. The rejected operation must
    // neither release the first receipt nor poison the third command.
    let start = session.resolve_join(&cmd_c).unwrap().start;
    session.observe_start(&cmd_c, 4, &start, 2).unwrap();
    for (binding, receipt) in [(&a, &receipt_a), (&c, &receipt_c)] {
        deliver(&mut session, binding, receipt);
        let (held, take, idle) = terminal(binding, 0);
        session.observe_take(binding, &held, &take, &idle).unwrap();
    }
    for (binding, status, digest) in [
        (b, JoinStatus::Invalid, [0; 32]),
        (a, JoinStatus::StableLocal, a.placement.frame.digest),
        (c, JoinStatus::StableLocal, c.placement.frame.digest),
    ] {
        let got = session.poll_completion().unwrap().unwrap();
        assert_eq!(
            (got.binding, got.status, *got.digest()),
            (binding, status, digest)
        );
    }
    assert!(session.poll_completion().unwrap().is_none());
    assert!(!session.reject_invalid_head().unwrap());
    drop(session.try_finish().ok().expect("drained queue"));
    let reader = MemberReader::open(&path, ID).unwrap();
    assert_eq!(reader.read_frame(&b.placement).unwrap(), b"rejected");
    assert!(matches!(
        reader.recover_root(0),
        Err(Error::NoPublishedRoot)
    ));
}

#[test]
fn full_receipt_ring_retains_the_next_confirmation_until_stale_entries_drain() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let writer = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 65 * BLOCK).unwrap();
    let mut session = writer.receipt_session(NonZeroU64::MIN).unwrap();
    // Identical frames, all with distinct operations. Stop the receipt consumer
    // while aborts and their host completions continue to drain independently.
    for _ in 0..64 {
        let prepared = session.prepare(KEY, b"same").unwrap();
        let b = prepared.binding();
        let submitted = prepared.submit();
        let cmd = submitted.command();
        let receipt = submitted.persist().unwrap();
        session.observe_start(&cmd, 4, &b.join_start(), 2).unwrap();
        session.post_receipt(&b, &receipt).unwrap();
        session.request_abort(&b).unwrap();
        let (held, take, idle) = terminal(&b, 7);
        session.observe_take(&b, &held, &take, &idle).unwrap();
        assert_eq!(session.poll_completion().unwrap().unwrap().binding, b);
    }
    let mut session = session
        .try_finish()
        .err()
        .expect("unread receipts prevent clean drain");
    let old = session.receipt_head().unwrap().unwrap();
    let final_write = session.prepare(KEY, b"same").unwrap();
    let b = final_write.binding();
    let submitted = final_write.submit();
    let cmd = submitted.command();
    let confirmation = submitted.persist().unwrap();
    session.observe_start(&cmd, 4, &b.join_start(), 2).unwrap();
    assert!(matches!(
        session.post_receipt(&b, &confirmation),
        Err(Error::ReceiptQueueFull)
    ));
    assert_eq!(session.receipt_positions().producer, 64);
    assert_eq!(session.receipt_head().unwrap(), Some(old));
    assert!(session.discard_stale_receipt().unwrap());
    session.post_receipt(&b, &confirmation).unwrap();
    for _ in 1..64 {
        assert!(session.discard_stale_receipt().unwrap());
    }
    assert!(!session.discard_stale_receipt().unwrap());
    let head = session.receipt_head().unwrap().unwrap();
    assert_eq!(head.position, 64);
    assert_ne!(head.record, old.record);
    let (held, take, idle) = terminal(&b, 0);
    assert!(matches!(
        session.observe_take(&b, &held, &take, &idle),
        Err(Error::InvalidJoinTransfer)
    ));
    let mut ready = [0; 57];
    ready[48] = 2 << 3;
    let mut bus = [0xff; 216];
    bus[32] = 0;
    bus[215] &= !32;
    let base = bus;
    head.drive(&mut bus);
    assert_eq!(bus[..151], base[..151]);
    assert_eq!(bus[151] & 15, base[151] & 15);
    assert_eq!(bus[215] & 0xe0, base[215] & 0xe0);
    for bit in [1212, 1213, 1276, 1341, 1405, 1469, 1724] {
        let mut bad = bus;
        bad[bit / 8] ^= 1 << (bit % 8);
        assert!(matches!(
            session.observe_receipt(&b, head.position, &ready, &bad),
            Err(Error::InvalidReceiptTransfer)
        ));
    }
    assert!(session
        .observe_receipt(&b, old.position, &ready, &bus)
        .is_err());
    assert!(session
        .observe_receipt(&b, head.position, &held, &bus)
        .is_err());
    let mut addressed_abort = b.join_start();
    addressed_abort[32] = 0;
    addressed_abort[215] |= 32;
    head.drive(&mut addressed_abort);
    assert!(matches!(
        session.observe_receipt(&b, head.position, &ready, &addressed_abort),
        Err(Error::InvalidReceiptTransfer)
    ));
    assert_eq!(session.receipt_head().unwrap(), Some(head));
    session
        .observe_receipt(&b, head.position, &ready, &bus)
        .unwrap();
    assert!(session
        .observe_receipt(&b, head.position, &ready, &bus)
        .is_err());
    assert!(session.receipt_head().unwrap().is_none());
    assert_eq!(session.receipt_positions().discarded, 64);
    assert_eq!(session.receipt_positions().consumer, 65);
    session.observe_take(&b, &held, &take, &idle).unwrap();
    let result = session.poll_completion().unwrap().unwrap();
    assert_eq!(
        (result.binding, result.status),
        (b, JoinStatus::StableLocal)
    );
    drop(session.try_finish().ok().expect("all three queues drained"));
    assert_eq!(
        MemberReader::open(&path, ID)
            .unwrap()
            .read_frame(&b.placement)
            .unwrap(),
        b"same"
    );
}

#[test]
fn stopped_completion_consumer_backpressures_writes_and_drains_in_take_order() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let writer = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 65 * BLOCK).unwrap();
    let mut session = writer.receipt_session(NonZeroU64::MIN).unwrap();
    let mut expected = Vec::new();
    let mut live = Vec::new();
    for i in 0..64u8 {
        let prepared = session.prepare(KEY, &[i]).unwrap();
        let b = prepared.binding();
        let submitted = prepared.submit();
        let command = submitted.command();
        let receipt = submitted.persist().unwrap();
        session
            .observe_start(&command, 4, &b.join_start(), 2)
            .unwrap();
        if i < 49 {
            deliver(&mut session, &b, &receipt);
            let (held, take, idle) = terminal(&b, 0);
            session.observe_take(&b, &held, &take, &idle).unwrap();
            expected.push((b, JoinStatus::StableLocal, b.placement.frame.digest));
        } else {
            live.push(b);
        }
    }
    // One staging page is free. Its would-be completion is already spoken for.
    assert!(matches!(
        session.prepare(KEY, b"no credit"),
        Err(Error::CompletionQueueFull)
    ));
    for b in live.into_iter().rev() {
        let (held, take, idle) = terminal(&b, 5);
        let mut bad = held;
        bad[..32].copy_from_slice(&b.placement.frame.digest);
        bad[0] ^= 1;
        session.observe_take(&b, &bad, &take, &idle).unwrap();
        expected.push((
            b,
            JoinStatus::IntegrityMismatch,
            bad[..32].try_into().unwrap(),
        ));
    }
    // All work is retired, but a full unread ring still owns its credits.
    let mut session = session.try_finish().err().expect("unread completions");
    assert!(matches!(
        session.prepare(KEY, b"still full"),
        Err(Error::CompletionQueueFull)
    ));
    let first = session.poll_completion().unwrap().unwrap();
    assert_eq!((first.binding, first.status, *first.digest()), expected[0]);
    let prepared = session.prepare(KEY, b"last").unwrap();
    let b = prepared.binding();
    let submitted = prepared.submit();
    let command = submitted.command();
    let receipt = submitted.persist().unwrap();
    // Ring cell zero now contains absolute position 64. Neither its previous
    // occupant nor the one-past publication limit can select these bytes.
    assert!(session.command_at(0).unwrap().is_none());
    assert!(session.command_at(65).unwrap().is_none());
    let wrapped = session.command_at(64).unwrap().unwrap();
    assert_eq!(wrapped.ring_window(), (64, 65));
    assert_eq!(wrapped.record(), &command);
    session
        .observe_start(&command, 4, &b.join_start(), 2)
        .unwrap();
    deliver(&mut session, &b, &receipt);
    let (held, take, idle) = terminal(&b, 0);
    session.observe_take(&b, &held, &take, &idle).unwrap();
    expected.push((b, JoinStatus::StableLocal, b.placement.frame.digest));
    assert_eq!(session.command_positions(), (65, 65));
    assert_eq!(session.command_head().unwrap(), None);
    for &want in &expected[1..] {
        let got = session.poll_completion().unwrap().unwrap();
        assert_eq!((got.binding, got.status, *got.digest()), want);
    }
    assert!(session.poll_completion().unwrap().is_none());
    drop(session.try_finish().ok().expect("clean drain"));
    let member = MemberReader::open(&path, ID).unwrap();
    assert_eq!(member.read_frame(&b.placement).unwrap(), b"last");
}

#[test]
fn reset_before_poll_preserves_retired_and_live_bindings_for_reconciliation() {
    let t = tempfile::tempdir().unwrap();
    let path = t.path().join("member");
    let writer = FreshMember::create_new(&path, ID, 2 * LABEL_AREA_BYTES + 2 * BLOCK).unwrap();
    let mut session = writer.receipt_session(NonZeroU64::MIN).unwrap();
    let first = session.prepare(KEY, b"retired").unwrap();
    let a = first.binding();
    let submitted = first.submit();
    let command = submitted.command();
    let receipt = submitted.persist().unwrap();
    session
        .observe_start(&command, 4, &a.join_start(), 2)
        .unwrap();
    deliver(&mut session, &a, &receipt);
    let (held, take, idle) = terminal(&a, 0);
    session.observe_take(&a, &held, &take, &idle).unwrap();
    let second = session.prepare(KEY, b"waiting").unwrap();
    let b = second.binding();
    let second = second.submit();
    let cmd = second.command();
    let receipt = second.persist().unwrap();
    session.observe_start(&cmd, 4, &b.join_start(), 2).unwrap();
    session.post_receipt(&b, &receipt).unwrap();
    let rx = session.receipt_head().unwrap().unwrap();
    let mut reset = [0; 216];
    rx.drive(&mut reset);
    reset[32] = 8;
    assert!(matches!(
        session.observe_receipt(&b, rx.position, &idle, &reset),
        Err(Error::ReceiptSessionQuarantined)
    ));
    assert!(matches!(
        session.poll_completion(),
        Err(Error::ReceiptSessionQuarantined)
    ));
    let remaining: Vec<_> = session.outstanding().copied().collect();
    assert_eq!(remaining.len(), 2);
    assert!(remaining.contains(&a) && remaining.contains(&b));
    assert!(session.try_finish().is_err());
}

#[test]
fn reopen_and_verify_frames_without_reusing_or_crossing_label_space() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    let size = 2 * LABEL_AREA_BYTES + 2 * BLOCK;
    let (a, b) = {
        let mut writer = FreshMember::create_new(&p, ID, size).unwrap();
        assert!(matches!(
            writer.persist_frame(KEY, &[0; MAX_PAYLOAD + 1]),
            Err(Error::Frame(FrameError::PayloadTooLarge))
        ));
        let a = writer.persist_frame(KEY, b"old content").unwrap();
        let b = writer
            .persist_frame(FrameKey { version: 14, ..KEY }, b"new content")
            .unwrap();
        assert_eq!(
            (a.offset, b.offset),
            (LABEL_AREA_BYTES, LABEL_AREA_BYTES + BLOCK)
        );
        assert!(matches!(
            writer.persist_frame(KEY, b"no room"),
            Err(Error::NoSpace)
        ));
        (a, b)
    };
    let reader = MemberReader::open(&p, ID).unwrap();
    assert_eq!(reader.read_frame(&a).unwrap(), b"old content");
    assert_eq!(reader.read_frame(&b).unwrap(), b"new content");
    // Wrong references must not be interpreted by parsing whatever is at the offset.
    let mut bad = a;
    for offset in [0, a.offset + 1, size - LABEL_AREA_BYTES, u64::MAX] {
        bad.offset = offset;
        assert!(matches!(reader.read_frame(&bad), Err(Error::InvalidOffset)));
    }
    bad.offset = b.offset;
    assert!(matches!(
        reader.read_frame(&bad),
        Err(Error::Frame(FrameError::HeaderMismatch))
    ));
    bad = a;
    bad.identity.member[0] ^= 1;
    assert!(matches!(reader.read_frame(&bad), Err(Error::WrongMember)));
    bad = a;
    bad.allocation_generation = NonZeroU64::new(2).unwrap();
    assert!(matches!(
        reader.read_frame(&bad),
        Err(Error::UnsupportedAllocationGeneration)
    ));
    drop(reader);
    let media = OpenOptions::new().write(true).open(&p).unwrap();
    media
        .write_all_at(b"X", a.offset + HEADER_BYTES as u64)
        .unwrap();
    media.sync_all().unwrap();
    drop(media);
    let reopened = MemberReader::open(&p, ID).unwrap();
    assert!(matches!(
        reopened.read_frame(&a),
        Err(Error::Frame(FrameError::DigestMismatch))
    ));
    assert_eq!(reopened.read_frame(&b).unwrap(), b"new content");
}

#[test]
fn create_is_nondestructive_and_both_labels_must_match_expected_identity() {
    let t = tempfile::tempdir().unwrap();
    let p = t.path().join("member");
    for size in [
        0,
        2 * LABEL_AREA_BYTES,
        2 * LABEL_AREA_BYTES + BLOCK + 1,
        1 << 63,
    ] {
        assert!(matches!(
            FreshMember::create_new(&p, ID, size),
            Err(Error::InvalidCapacity)
        ));
        assert!(!p.exists());
    }
    let size = 2 * LABEL_AREA_BYTES + BLOCK;
    drop(FreshMember::create_new(&p, ID, size).unwrap());
    assert!(
        matches!(FreshMember::create_new(&p, ID, size),Err(Error::Io(e)) if e.kind()==std::io::ErrorKind::AlreadyExists)
    );
    let alias = t.path().join("member-link");
    std::os::unix::fs::symlink(&p, &alias).unwrap();
    assert!(matches!(MemberReader::open(&alias, ID), Err(Error::Io(_))));
    let mut foreign = ID;
    foreign.pool[2] ^= 2;
    assert!(matches!(
        MemberReader::open(&p, foreign),
        Err(Error::LabelMismatch { offset: 0 })
    ));
    let backup = size - LABEL_AREA_BYTES;
    let mut labels = [[0; FRAME_BYTES]; 2];
    let read = File::open(&p).unwrap();
    read.read_exact_at(&mut labels[0], 0).unwrap();
    read.read_exact_at(&mut labels[1], backup).unwrap();
    assert_eq!(labels[0], labels[1]);
    let media = OpenOptions::new().write(true).open(&p).unwrap();
    media.write_all_at(b"!", backup).unwrap();
    media.sync_all().unwrap();
    assert!(
        matches!(MemberReader::open(&p, ID),Err(Error::LabelMismatch { offset }) if offset == backup)
    );
}
