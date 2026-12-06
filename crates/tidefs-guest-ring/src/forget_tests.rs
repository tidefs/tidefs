// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

const NODE: u64 = 0x0102_0304_0506_0708;
fn post(m: &MmapRegion<()>, mask: usize, address: u64, base: u16, count: u64) {
    let bad = |i: usize| mask & (1usize << i) != 0;
    let v = m.as_volatile_slice();
    let mut raw = [0xa5; 48];
    raw[..4].copy_from_slice(&(if bad(2) { 47u32 } else { 48 }).to_le_bytes());
    raw[4..8].copy_from_slice(&(if bad(3) { 1u32 } else { 2 }).to_le_bytes());
    raw[36..38].copy_from_slice(&u16::from(bad(4)).to_le_bytes());
    raw[16..24].copy_from_slice(&(if bad(5) { 0 } else { NODE }).to_le_bytes());
    raw[40..48].copy_from_slice(&(if bad(6) { 0 } else { count }).to_le_bytes());
    v.write_slice(&raw, HDR).unwrap();
    descriptor(
        m,
        3,
        address,
        if bad(1) { 49 } else { 48 },
        if bad(0) { 2 } else { 0 },
        u16::MAX,
    );
    v.write_slice(&3u16.to_le_bytes(), AV + 4 + 2 * usize::from(base % 4))
        .unwrap();
    v.write_slice(&[0x91; 8], US + 4 + 8 * usize::from(base % 4))
        .unwrap();
    v.store(base.to_le(), US + 2, Ordering::Relaxed).unwrap();
    v.store(base.wrapping_add(1).to_le(), AV + 2, Ordering::Release)
        .unwrap();
}
#[test]
fn forget_wire_matrix_changes_only_used_metadata() {
    for (mask, verdict) in include_str!("../../../proofs/virtiofs-forget/cases.txt")
        .trim()
        .bytes()
        .enumerate()
    {
        let (backend, guest) = pair();
        post(&guest, mask, GPA + HDR as u64, u16::MAX, 1);
        let mut expected = read::<4096>(&guest, 0);
        let mut session = LookupSession::new(1);
        session.grant_lookup(NODE).unwrap();
        let result = session.with_forget_mapping(backend, layout(), GPA, u16::MAX, |ring| {
            assert!(ring.serve_one()?);
            assert!(!ring.serve_one()?);
            ring.stop()
        });
        if verdict == b'A' {
            assert_eq!(result.unwrap(), 0);
            expected[US + 2..US + 4].fill(0);
            expected[US + 28..US + 36].copy_from_slice(&3u64.to_le_bytes());
            session.grant_lookup(NODE + 1).unwrap();
        } else {
            assert_eq!(verdict, b'X');
            assert!(result.is_err());
            assert!(session.grant_lookup(NODE).is_err());
        }
        assert_eq!(read::<4096>(&guest, 0), expected, "wire case {mask}");
    }
}

#[test]
fn forget_debits_only_its_attachment_and_clean_rebind_keeps_the_remainder() {
    let mut a = LookupSession::new(1);
    let mut b = LookupSession::new(1);
    assert!(a.grant_lookup(0).is_err());
    a.grant_lookup(NODE).unwrap();
    b.grant_lookup(NODE).unwrap();
    // Three credits on A, one on B; forgetting two on A must leave one there.
    let (backend, guest) = pair();
    post(&guest, 0, GPA + HDR as u64, 0, 2);
    let cursor = a
        .with_forget_mapping(backend, layout(), GPA, 0, |ring| {
            ring.grant_lookup(NODE)?;
            ring.grant_lookup(NODE)?;
            assert!(ring.grant_lookup(NODE + 1).is_err());
            assert!(ring.serve_one()?);
            ring.stop()
        })
        .unwrap();
    assert_eq!(cursor, 1);
    assert!(a.grant_lookup(NODE + 1).is_err());
    let (backend, guest) = pair();
    post(&guest, 0, GPA + HDR as u64, 0, 2);
    let before = read::<4096>(&guest, 0);
    assert!(b
        .with_forget_mapping(backend, layout(), GPA, 0, |ring| {
            assert!(ring.serve_one().is_err());
            assert!(ring.serve_one().is_err());
            assert!(ring.grant_lookup(NODE).is_err());
            ring.stop()
        })
        .is_err());
    assert_eq!(read::<4096>(&guest, 0), before);
    assert!(b.grant_lookup(NODE).is_err());
    let (backend, guest) = pair();
    post(&guest, 0, GPA + HDR as u64, cursor, 1);
    a.with_forget_mapping(backend, layout(), GPA, cursor, |ring| {
        assert!(ring.serve_one()?);
        ring.grant_lookup(NODE + 1)?;
        assert_eq!(ring.stop()?, 2);
        Ok(())
    })
    .unwrap();
    a.reset();
    assert!(a.grant_lookup(NODE + 1).is_err());
}

#[test]
fn full_width_overforget_and_bad_addresses_never_publish() {
    for (address, count) in [
        (GPA + HDR as u64, 0x1_0000_0001),
        (GPA - 1, 1),
        (u64::MAX, 1),
        (GPA + 4096 - 47, 1),
        (GPA + 16, 1),
        (GPA + AV as u64, 1),
        (GPA + US as u64 - 47, 1),
    ] {
        let (backend, guest) = pair();
        post(&guest, 0, address, 0, count);
        let before = read::<4096>(&guest, 0);
        let mut session = LookupSession::new(1);
        session.grant_lookup(NODE).unwrap();
        assert!(session
            .with_forget_mapping(backend, layout(), GPA, 0, |ring| {
                ring.serve_one()?;
                ring.stop()
            })
            .is_err());
        assert_eq!(read::<4096>(&guest, 0), before);
    }
}

#[test]
fn abandoned_or_uncertain_queue_cannot_reopen_the_ledger() {
    for exit in 0..3 {
        let mut session = LookupSession::new(1);
        session.grant_lookup(NODE).unwrap();
        let (backend, guest) = pair();
        post(&guest, 0, GPA + HDR as u64, 0, 1);
        let result = catch_unwind(AssertUnwindSafe(|| {
            session.with_forget_mapping(backend, layout(), GPA, 0, |ring| {
                assert!(ring.serve_one()?);
                match exit {
                    0 => Ok(()), // Returned without stopping.
                    1 => {
                        ring.stop()?;
                        Err(io::Error::other("lost stop reply"))
                    }
                    _ => panic!("lost queue owner"),
                }
            })
        }));
        if exit == 2 {
            assert!(result.is_err());
        } else {
            assert!(result.unwrap().is_err());
        }
        assert_eq!(index(&guest, US + 2).unwrap(), 1);
        assert!(session.grant_lookup(NODE).is_err());
        let (backend, _) = pair();
        assert!(session
            .with_forget_mapping(backend, layout(), GPA, 0, |_| -> Result<()> {
                panic!("reopened")
            })
            .is_err());
    }
}

#[test]
fn rejected_layout_does_not_consume_a_live_session() {
    let mut session = LookupSession::new(1);
    session.grant_lookup(NODE).unwrap();
    let (backend, _) = pair();
    assert!(session
        .with_forget_mapping(backend, layout(), GPA, 1, |_| -> Result<()> {
            panic!("bad base bound")
        })
        .is_err());
    assert!(session.grant_lookup(NODE + 1).is_err());
    let (backend, guest) = pair();
    post(&guest, 0, GPA + HDR as u64, 0, 1);
    session
        .with_forget_mapping(backend, layout(), GPA, 0, |ring| {
            assert!(ring.serve_one()?);
            ring.stop()
        })
        .unwrap();
}
