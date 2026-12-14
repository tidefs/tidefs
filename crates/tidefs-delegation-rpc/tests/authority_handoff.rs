// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use rustls::{pki_types::CertificateDer, RootCertStore};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    num::NonZeroU64 as Nz,
    path::Path,
    time::{Duration, Instant},
};
use tidefs_delegation_rpc::{
    authority::*, Access, Holder, PendingRecall, QualifiedReturn, ReturnPermit, ReturnReceiver,
    Scope,
};
#[path = "support/certs.rs"]
mod certs;
use certs::leaf;
const POOL: [u8; 16] = [1; 16];
const DATASET: [u8; 16] = [2; 16];
const ROOT: [u8; 32] = [3; 32];
fn nz(i: u64) -> Nz {
    Nz::new(i).unwrap()
}
fn returned<'a>(
    rx: &ReturnReceiver,
    server: &CertificateDer<'_>,
    p: &'a PendingRecall,
    permit: ReturnPermit,
) -> QualifiedReturn<'a> {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let tx = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (s, _) = l.accept().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    std::thread::scope(|t| {
        let w = t.spawn(|| permit.send(tx, "localhost".try_into().unwrap(), server, deadline));
        let q = rx.receive(s, p, deadline).unwrap();
        w.join().unwrap().unwrap();
        q
    })
}
// Test driver supplies already-decided slots. It does NOT run an election or
// decide commitment. Keep only the encoded records on disk for recovery.
struct Prefix<'a> {
    path: &'a Path,
    index: u64,
    term: u64,
    expected: Vec<Decision>,
}
impl Prefix<'_> {
    fn append(&mut self, t: &mut Reservations, c: ReservationCommand) -> Decision {
        let record = c.log_payload();
        self.index += 1;
        let pos = LogPosition {
            index: nz(self.index),
            term: nz(self.term),
            config: nz(1),
        };
        let mut f = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.path)
            .unwrap();
        f.write_all(&self.term.to_le_bytes()).unwrap();
        f.write_all(&(record.len() as u32).to_le_bytes()).unwrap();
        f.write_all(&record).unwrap();
        f.sync_all().unwrap();
        let d = t.apply_committed(pos, ROOT, Some(&c)).unwrap();
        self.expected.push(d);
        d
    }
    fn replay(&self) -> Reservations {
        self.replay_dataset(DATASET)
    }
    fn replay_dataset(&self, dataset: [u8; 16]) -> Reservations {
        self.replay_for(dataset, None)
    }
    fn replay_for(&self, dataset: [u8; 16], slots: Option<u8>) -> Reservations {
        self.replay_for_tiers(dataset, slots, None)
    }
    fn replay_for_tiers(&self, dataset: [u8; 16], ram: Option<u8>, disk: Option<u8>) -> Reservations {
        let mut r = Reservations::with_peer_cache_limits(POOL, dataset, ram, disk);
        let mut file = File::open(self.path).unwrap();
        for (i, want) in self.expected.iter().enumerate() {
            let mut term = [0; 8];
            file.read_exact(&mut term).unwrap();
            let mut len = [0; 4];
            file.read_exact(&mut len).unwrap();
            let mut rec = vec![0; u32::from_le_bytes(len) as usize];
            file.read_exact(&mut rec).unwrap();
            let pos = LogPosition {
                index: nz(i as u64 + 1),
                term: nz(u64::from_le_bytes(term)),
                config: nz(1),
            };
            assert_eq!(r.apply_committed_payload(pos, ROOT, &rec), Ok(*want));
        }
        assert_eq!(file.read(&mut [0]).unwrap(), 0);
        r
    }
}
#[test]
fn reader_return_is_bound_to_the_dataset_and_the_exact_grant() {
    const SIBLING: [u8; 16] = [9; 16];
    let dir = tempfile::tempdir().unwrap();
    let path_a = dir.path().join("committed-a");
    let path_b = dir.path().join("committed-b");
    let prefix = |path| Prefix { path, index: 0, term: 1, expected: Vec::new() };
    let (mut la, mut lb) = (prefix(&path_a), prefix(&path_b));
    let mut a = Reservations::from_genesis(POOL, DATASET);
    let mut b = Reservations::from_genesis(POOL, SIBLING);
    let k = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&k).unwrap();
    let server = leaf(&ca, &k, ExtendedKeyUsagePurpose::ServerAuth);
    let client = leaf(&ca, &k, ExtendedKeyUsagePurpose::ClientAuth);
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let rx = ReturnReceiver::new(roots.clone(), vec![server.cert.clone()], server.key).unwrap();
    let ca = EnrolledHolder {
        scope: Scope { pool: POOL, dataset: DATASET, holder: [1; 16], incarnation: Nz::MIN },
        leaf: client.cert.clone(),
    };
    let cb = EnrolledHolder {
        scope: Scope { dataset: SIBLING, ..ca.scope },
        leaf: ca.leaf.clone(),
    };
    let holder = Holder::start(dir.path(), ca.scope, roots, vec![client.cert], client.key).unwrap();
    let request = |t: &Reservations, client: &EnrolledHolder, sequence| {
        t.try_acquire(client.clone(), Access::Read, nz(sequence)).unwrap()
    };
    let issue = |t: &mut Reservations, log: &mut Prefix<'_>, client, sequence| {
        let cmd = request(t, client, sequence);
        let Decision::Offered(offer) = log.append(t, cmd) else { panic!("expected a reader") };
        offer
    };
    let ga = issue(&mut a, &mut la, &ca, 1);
    let gb = issue(&mut b, &mut lb, &cb, 1);
    assert_eq!(ga.serial, gb.serial);
    holder.offer(ga).unwrap();
    let ra = a.recall(ga).unwrap();
    let rb = b.recall(gb).unwrap();
    assert_eq!(la.append(&mut a, ra), Decision::Recalling);
    assert_eq!(lb.append(&mut b, rb), Decision::Recalling);
    let pa = a.pending(ca.scope, ga.serial).unwrap();
    let pb = b.pending(cb.scope, gb.serial).unwrap();
    assert_eq!(pa.recall.correlation, pb.recall.correlation);
    let evidence = returned(&rx, &server.cert, &pa, holder.recall(&pa.recall).unwrap().unwrap());
    assert!(b.propose_return(&evidence).is_none());
    let release = a.propose_return(&evidence).unwrap();
    // Both journals have the same term and position; only the full scope differs.
    assert_eq!(b.apply_committed_payload(
        LogPosition { index: nz(3), term: Nz::MIN, config: Nz::MIN }, ROOT, &release.log_payload(),
    ), Err(ApplyError::WrongDataset));
    assert_eq!(b.pending(cb.scope, gb.serial).unwrap(), pb);
    assert_eq!(la.append(&mut a, release.clone()), Decision::Released);
    assert_eq!(a.release_receipt(&pa), Some(nz(3)));

    a = la.replay();
    la.term = 2;
    let successor = issue(&mut a, &mut la, &ca, 2);
    assert_ne!(successor.serial, ga.serial);
    let close_successor = a.recall(successor).unwrap();
    assert_eq!(la.append(&mut a, close_successor), Decision::Recalling);
    let next = a.pending(ca.scope, successor.serial).unwrap();
    assert_eq!(la.append(&mut a, release), Decision::Stale);
    assert_eq!(a.pending(ca.scope, successor.serial), Some(next));
    assert_eq!(a.release_receipt(&pa), Some(nz(3)));
    assert!(la.replay().blockers().any(|offer| offer == successor));
    assert!(lb.replay_dataset(SIBLING).blockers().any(|offer| offer == gb));
}

#[test]
fn one_peer_allowance_survives_replay_and_recall_until_exact_return() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Prefix { path: &dir.path().join("committed-input"), index: 0, term: 1, expected: Vec::new() };
    let k = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&k).unwrap();
    let server = leaf(&ca, &k, ExtendedKeyUsagePurpose::ServerAuth);
    let certificate = leaf(&ca, &k, ExtendedKeyUsagePurpose::ClientAuth);
    let a = EnrolledHolder {
        scope: Scope { pool: POOL, dataset: DATASET, holder: [1; 16], incarnation: Nz::MIN },
        leaf: certificate.cert.clone(),
    };
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let holder = Holder::start(dir.path(), a.scope, roots.clone(), vec![certificate.cert], certificate.key).unwrap();
    let rx = ReturnReceiver::new(roots, vec![server.cert.clone()], server.key).unwrap();
    let mut t = Reservations::with_peer_cache_slots(POOL, DATASET, Some(1));
    let req = t.try_acquire_with_cache(a.clone(), Access::Read, Nz::MIN, true).unwrap();
    let record = req.log_payload();
    assert_eq!(record[5], 14, "must not collide with retirement or maintenance");
    assert!(!ReservationCommand::valid_payload(POOL, DATASET, true, &record));
    assert!(ReservationCommand::valid_budgeted_payload(POOL, DATASET, &record));
    assert!(!ReservationCommand::valid_budgeted_payload(POOL, [0; 16], &record));
    let mut unconfigured = Reservations::from_genesis(POOL, DATASET);
    let pos = LogPosition { index: Nz::MIN, term: Nz::MIN, config: Nz::MIN };
    assert!(unconfigured.apply_committed_payload(pos, ROOT, &record).is_err());
    assert_eq!(unconfigured.applied_index(), None);
    let mut zero = Reservations::with_peer_cache_slots(POOL, DATASET, Some(0));
    assert!(matches!(zero.apply_committed_payload(pos, ROOT, &record), Ok(Decision::Offered(_))));
    let Decision::OfferedCached(offer) = log.append(&mut t, req.clone()) else { panic!("first reader not charged") };
    holder.offer(offer).unwrap();
    let (cache_pin, _) = holder.begin_read_view(offer.serial).unwrap();
    assert_eq!(log.append(&mut t, req), Decision::OfferedCached(offer));
    assert_eq!(t.prior_attempt(&a, Access::Read, Nz::MIN), Some(Decision::Stale));
    let recall = t.recall(offer).unwrap();
    assert_eq!(log.append(&mut t, recall), Decision::Recalling);
    t = log.replay_for(DATASET, Some(1));
    log.term = 2;
    let another = |n, table: &Reservations| table.try_acquire_with_cache(EnrolledHolder {
        scope: Scope { holder: [n; 16], ..a.scope }, leaf: vec![n].into(),
    }, Access::Read, Nz::MIN, true).unwrap();
    let b = another(2, &t);
    let uncached = log.append(&mut t, b.clone());
    assert!(matches!(uncached, Decision::Offered(_)));
    let recall = t.recall(offer).unwrap();
    assert_eq!(log.append(&mut t, recall), Decision::Recalling);
    let pending = t.pending(a.scope, offer.serial).unwrap();
    assert!(holder.recall(&pending.recall).unwrap().is_none());
    cache_pin.complete().unwrap();
    let evidence = returned(&rx, &server.cert, &pending, holder.recall(&pending.recall).unwrap().unwrap());
    let release = t.propose_return(&evidence).unwrap();
    assert_eq!(log.append(&mut t, release), Decision::Released);
    // Neither a retry nor another term upgrades an already decided reader.
    assert_eq!(log.append(&mut t, b), uncached);
    let c = another(3, &t);
    assert!(matches!(log.append(&mut t, c), Decision::OfferedCached(_)));
    log.replay_for(DATASET, Some(1));
}

#[test]
fn disk_and_ram_admit_independently_and_replay_the_exact_intent() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Prefix { path: &dir.path().join("committed-input"), index: 0, term: 1, expected: Vec::new() };
    let mut table = Reservations::with_peer_cache_limits(POOL, DATASET, Some(2), Some(1));
    let enrolled = |n| EnrolledHolder {
        scope: Scope { pool: POOL, dataset: DATASET, holder: [n; 16], incarnation: Nz::MIN },
        leaf: vec![n].into(),
    };
    let a = enrolled(1);
    assert!(table.try_acquire_with_tiers(a.clone(), Access::Write, Nz::MIN, CacheTiers::Disk).is_err());
    let command = |t: &Reservations, n, tiers| t.try_acquire_with_tiers(enrolled(n), Access::Read, Nz::MIN, tiers).unwrap();
    let initial = command(&table, 1, CacheTiers::Both);
    let payload = initial.log_payload();
    assert!(!ReservationCommand::valid_with_tiers(POOL, DATASET, true, CacheTiers::Ram, &payload));
    assert!(!ReservationCommand::valid_with_tiers(POOL, DATASET, true, CacheTiers::Disk, &payload));
    assert!(ReservationCommand::valid_with_tiers(POOL, DATASET, true, CacheTiers::Both, &payload));
    let Decision::OfferedBoth(first) = log.append(&mut table, initial.clone()) else { panic!("expected both tiers") };
    table = log.replay_for_tiers(DATASET, Some(2), Some(1));
    log.term = 2;
    assert_eq!(log.append(&mut table, initial), Decision::OfferedBoth(first));
    let changed = command(&table, 1, CacheTiers::Ram);
    assert_eq!(log.append(&mut table, changed), Decision::Stale);
    let next = command(&table, 2, CacheTiers::Both);
    assert!(matches!(log.append(&mut table, next), Decision::OfferedCached(_)));
    let full = command(&table, 3, CacheTiers::Both);
    assert!(matches!(log.append(&mut table, full), Decision::Offered(_)));
    log.replay_for_tiers(DATASET, Some(2), Some(1));
}

#[test]
fn two_reader_returns_must_apply_before_writer_and_replay_survives_round_change() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("committed-input");
    let mut log = Prefix {
        path: &path,
        index: 0,
        term: 1,
        expected: Vec::new(),
    };
    let k = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&k).unwrap();
    let server = leaf(&ca, &k, ExtendedKeyUsagePurpose::ServerAuth);
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let rx = ReturnReceiver::new(roots.clone(), vec![server.cert.clone()], server.key).unwrap();
    let client = |n| {
        let leaf = leaf(&ca, &k, ExtendedKeyUsagePurpose::ClientAuth);
        let c = EnrolledHolder {
            scope: Scope {
                pool: POOL,
                dataset: DATASET,
                holder: [n; 16],
                incarnation: nz(1),
            },
            leaf: leaf.cert.clone(),
        };
        let h = Holder::start(
            dir.path(),
            c.scope,
            roots.clone(),
            vec![leaf.cert],
            leaf.key,
        )
        .unwrap();
        (c, h)
    };
    let (a, ha) = client(4);
    let (b, hb) = client(5);
    let (w, hw) = client(6);
    let (late, _) = client(7);
    let mut t = Reservations::from_genesis(POOL, DATASET);
    macro_rules! apply {
        ($cmd:expr) => {{
            let c = $cmd;
            log.append(&mut t, c)
        }};
    }
    let original = t.acquire(a.clone(), Access::Read).unwrap();
    let Decision::Offered(ga) = apply!(original.clone()) else {
        panic!()
    };
    let Decision::Offered(gb) = apply!(t.acquire(b.clone(), Access::Read).unwrap()) else {
        panic!()
    };
    ha.offer(ga).unwrap();
    hb.offer(gb).unwrap();
    let busy = hb.begin(gb.serial, Access::Read).unwrap();
    let Decision::Waiting(ticket) = apply!(t.acquire(w, Access::Write).unwrap()) else {
        panic!()
    };
    assert_eq!(
        apply!(t.acquire(late, Access::Read).unwrap()),
        Decision::Busy
    );
    for g in [ga, gb] {
        assert_eq!(apply!(t.recall(g).unwrap()), Decision::Recalling);
    }
    let pa = t.pending(a.scope, ga.serial).unwrap();
    let pb = t.pending(b.scope, gb.serial).unwrap();
    let ea = returned(
        &rx,
        &server.cert,
        &pa,
        ha.recall(&pa.recall).unwrap().unwrap(),
    );
    assert!(hb.recall(&pb.recall).unwrap().is_none());
    busy.complete().unwrap();
    let eb = returned(
        &rx,
        &server.cert,
        &pb,
        hb.recall(&pb.recall).unwrap().unwrap(),
    );
    let ra = t.propose_return(&ea).unwrap();
    let stale_b = t.propose_return(&eb).unwrap();
    assert_eq!(t.blockers().count(), 2);
    assert_eq!(apply!(t.activate_writer(ticket)), Decision::Busy);
    assert_eq!(apply!(ra.clone()), Decision::Released);
    assert_eq!(apply!(ra), Decision::Stale);
    assert_eq!(apply!(t.activate_writer(ticket)), Decision::Busy);
    drop(t);
    t = log.replay();
    assert_eq!(t.blockers().collect::<Vec<_>>(), [gb]);
    assert_eq!(t.waiting_ticket(), Some(ticket));
    // Old request reached the stream before the leader changed; its uncommitted
    // proposal is NOT authority to release under the new term.
    log.term = 2;
    assert_eq!(apply!(stale_b), Decision::Stale);
    assert!(t.propose_return(&eb).is_none());
    assert_eq!(apply!(t.recall(gb).unwrap()), Decision::Recalling);
    let new_b = t.pending(b.scope, gb.serial).unwrap();
    assert_ne!(pb.recall.correlation, new_b.recall.correlation);
    let retry = returned(
        &rx,
        &server.cert,
        &new_b,
        hb.recall(&new_b.recall).unwrap().unwrap(),
    );
    assert_eq!(
        apply!(t.propose_return(&retry).unwrap()),
        Decision::Released
    );
    let Decision::Offered(gw) = apply!(t.activate_writer(ticket)) else {
        panic!()
    };
    assert_eq!(gw.mode, Access::Write);
    hw.offer(gw).unwrap();
    hw.begin(gw.serial, Access::Write)
        .unwrap()
        .complete()
        .unwrap();
    assert_eq!(apply!(original), Decision::Stale);
    assert_eq!(log.replay().blockers().collect::<Vec<_>>(), [gw]);
    let next = LogPosition {
        index: nz(log.index + 1),
        term: nz(2),
        config: nz(1),
    };
    let mut bad = t.cancel_writer(ticket).log_payload();
    bad.push(0);
    assert_eq!(
        t.apply_committed_payload(next, ROOT, &bad),
        Err(ApplyError::InvalidRecord)
    );
    assert_eq!(
        t.apply_committed(
            LogPosition {
                index: nz(log.index + 2),
                ..next
            },
            ROOT,
            None
        ),
        Err(ApplyError::OutOfOrder)
    );
    assert_eq!(t.apply_committed(next, ROOT, None), Ok(Decision::NoChange));
}
