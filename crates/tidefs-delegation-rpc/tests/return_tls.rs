// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::io::{self, Write};
use std::net::{TcpListener, TcpStream};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use tidefs_delegation_rpc::{PendingRecall, QualifiedReturn, Recall, ReturnReceiver, Scope, ALPN};

#[path = "support/certs.rs"]
mod certs;
use certs::{leaf, Leaf};

fn client(roots: &RootCertStore, leaf: &Leaf) -> Arc<ClientConfig> {
    let mut c = ClientConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
        .with_root_certificates(roots.clone())
        .with_client_auth_cert(vec![leaf.cert.clone()], leaf.key.clone_key())
        .unwrap();
    c.alpn_protocols = vec![ALPN.to_vec()];
    Arc::new(c)
}

// Fresh connection and handshake for every delivery. Observe the receiver's
// decision, not just whether the client managed to enqueue a write.
fn deliver<'a>(
    rx: &ReturnReceiver,
    p: &'a PendingRecall,
    c: Arc<ClientConfig>,
    bytes: &[u8],
    clean: bool,
) -> io::Result<QualifiedReturn<'a>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let tcp = TcpStream::connect(listener.local_addr()?)?;
    let timeout = Duration::from_secs(3);
    tcp.set_read_timeout(Some(timeout))?;
    tcp.set_write_timeout(Some(timeout))?;
    let (incoming, _) = listener.accept()?;
    std::thread::scope(|s| {
        let peer = s.spawn(move || -> io::Result<()> {
            let tls = ClientConnection::new(c, "localhost".try_into().unwrap()).unwrap();
            let mut tx = StreamOwned::new(tls, tcp);
            tx.write_all(bytes)?;
            if clean {
                tx.conn.send_close_notify();
            }
            tx.flush()
        });
        let outcome = rx.receive(incoming, p, Instant::now() + timeout);
        let sent = peer.join().unwrap();
        if outcome.is_ok() {
            sent?;
        }
        outcome
    })
}

#[test]
fn return_binds_cache_domain_and_committed_recall() {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let endpoint = leaf(&ca, &ca_key, ExtendedKeyUsagePurpose::ServerAuth);
    let reader = leaf(&ca, &ca_key, ExtendedKeyUsagePurpose::ClientAuth);
    let other = leaf(&ca, &ca_key, ExtendedKeyUsagePurpose::ClientAuth);
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let rx = ReturnReceiver::new(roots.clone(), vec![endpoint.cert], endpoint.key).unwrap();
    let a = client(&roots, &reader);
    let b = client(&roots, &other);
    let nz = |x| NonZeroU64::new(x).unwrap();
    let p = PendingRecall {
        holder_leaf: reader.cert,
        recall: Recall {
            scope: Scope {
                pool: [1; 16],
                holder: [2; 16],
                incarnation: nz(0x0304),
                dataset: [11; 16],
            },
            correlation: nz(0x0506),
            term: nz(0x0708),
            config: nz(0x090a),
            grant: nz(0x0c0d),
        },
    };
    // Independently encoded LE peer record, not a call to the server encoder.
    let mut wire = vec![
        84, 68, 82, 80, 1, 0, 0, 0, 3, 1, 0, 0, 84, 0, 0, 0, 24, 0, 0, 0,
    ];
    wire.extend([1; 16]);
    wire.extend([2; 16]);
    for i in [3, 5, 7, 9] {
        wire.extend([i + 1, i, 0, 0, 0, 0, 0, 0]);
    }
    wire.extend([11; 16]);
    wire.extend([13, 12, 0, 0, 0, 0, 0, 0]);
    let evidence = deliver(&rx, &p, a.clone(), &wire, true).unwrap();
    assert!(evidence.matches(&p));
    let mut successor = PendingRecall {
        recall: p.recall.clone(),
        holder_leaf: p.holder_leaf.clone(),
    };
    successor.recall.grant = nz(0x0c0e);
    assert!(!evidence.matches(&successor));
    // Both clients have valid credentials from the same CA and the same DNS name.
    assert_eq!(
        deliver(&rx, &p, b.clone(), &wire, true).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    let b_pending = PendingRecall {
        holder_leaf: other.cert,
        recall: p.recall.clone(),
    };
    assert!(deliver(&rx, &b_pending, b, &wire, true)
        .unwrap()
        .matches(&b_pending));
    assert!(!evidence.matches(&b_pending));
    // Correct holder, but wrong message family, length, pool, peer, incarnation,
    // round, term, configuration, dataset or serial: all must be refusals.
    for offset in [8, 16, 20, 36, 52, 60, 68, 76, 84, 100] {
        wire[offset] ^= 1;
        assert_eq!(
            deliver(&rx, &p, a.clone(), &wire, true).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "offset {offset}"
        );
        wire[offset] ^= 1;
    }
    assert!(deliver(&rx, &p, a.clone(), &wire[..107], true).is_err());
    assert!(deliver(&rx, &p, a.clone(), &wire, false).is_err());
    wire.push(0);
    assert_eq!(
        deliver(&rx, &p, a, &wire, true).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn returned_waits_for_matching_holder_work_and_cannot_reopen_after_restart() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use tidefs_delegation_rpc::{Access, BoundView, GateError, GrantOffer, Holder};

    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let endpoint = leaf(&ca, &ca_key, ExtendedKeyUsagePurpose::ServerAuth);
    let reader = leaf(&ca, &ca_key, ExtendedKeyUsagePurpose::ClientAuth);
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let rx = ReturnReceiver::new(roots.clone(), vec![endpoint.cert.clone()], endpoint.key).unwrap();
    let nz = |x| NonZeroU64::new(x).unwrap();
    let scope = Scope {
        pool: [1; 16],
        dataset: [2; 16],
        holder: [3; 16],
        incarnation: nz(1),
    };
    let dir = tempfile::tempdir().unwrap();
    let start = || {
        Holder::start(
            dir.path(),
            scope,
            roots.clone(),
            vec![reader.cert.clone()],
            reader.key.clone_key(),
        )
    };
    let h = start().unwrap();
    let r = Recall {
        scope,
        grant: nz(4),
        correlation: nz(5),
        term: nz(6),
        config: nz(7),
    };
    let o = GrantOffer {
        scope,
        serial: r.grant,
        mode: Access::Read,
        view: BoundView {
            applied_index: nz(8),
            root_digest: [9; 32],
        },
    };
    let old = Recall {
        grant: nz(1),
        ..r.clone()
    };
    assert!(h.recall(&old).unwrap().is_some());
    assert_eq!(
        h.offer(GrantOffer {
            serial: old.grant,
            ..o
        }),
        Err(GateError::Retired)
    );
    h.offer(o).unwrap();
    let first = h.begin(o.serial, Access::Read).unwrap();
    assert_eq!(first.read_view(), Some(o.view));
    assert!(matches!(
        h.begin(o.serial, Access::Write),
        Err(GateError::ReadOnly)
    ));
    let (mut control, mut worker) = UnixStream::pair().unwrap();
    worker
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let second = h.begin(o.serial, Access::Read).unwrap();
    std::thread::scope(|s| {
        let pending = s.spawn(move || {
            worker.read_exact(&mut [0]).unwrap();
            second.complete().unwrap();
        });
        let foreign = Recall {
            scope: Scope {
                incarnation: nz(2),
                ..scope
            },
            ..r.clone()
        };
        assert!(matches!(h.recall(&foreign), Err(GateError::ForeignScope)));
        assert!(h.recall(&r).unwrap().is_none());
        first.complete().unwrap();
        assert!(h.recall(&r).unwrap().is_none());
        assert!(matches!(
            h.begin(o.serial, Access::Read),
            Err(GateError::Retired)
        ));
        // A late recall for an older grant is returnable even while the newer one drains.
        assert!(h.recall(&old).unwrap().is_some());
        control.write_all(&[1]).unwrap();
        pending.join().unwrap();
    });
    let p = PendingRecall {
        recall: r.clone(),
        holder_leaf: reader.cert.clone(),
    };
    let permit = h.recall(&r).unwrap().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    for wrong_route in [true, false, false] {
        let send_socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (recv_socket, _) = listener.accept().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        std::thread::scope(|s| {
            let t = s.spawn(|| {
                permit.send(
                    send_socket,
                    "localhost".try_into().unwrap(),
                    if wrong_route {
                        &reader.cert
                    } else {
                        &endpoint.cert
                    },
                    deadline,
                )
            });
            let result = rx.receive(recv_socket, &p, deadline);
            let sent = t.join().unwrap();
            if wrong_route {
                assert_eq!(sent.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
                assert!(result.is_err());
            } else {
                sent.unwrap();
                assert!(result.unwrap().matches(&p));
            }
        });
    }
    let w = GrantOffer {
        serial: nz(5),
        mode: Access::Write,
        ..o
    };
    h.offer(w).unwrap();
    // A real committed read on a writer is a use, unlike a rejected frozen-view probe.
    let read = h.begin(w.serial, Access::Read).unwrap();
    assert!(read.read_view().is_none());
    read.complete().unwrap();
    assert!(matches!(h.attach_writer(w), Err(GateError::Occupied)));
    {
        let lost = h.begin(w.serial, Access::Write).unwrap();
        assert!(lost.read_view().is_none());
        // Drop without completion: a possibly submitted write may still run.
    }
    assert!(h
        .recall(&Recall {
            grant: w.serial,
            ..r
        })
        .unwrap()
        .is_none());
    assert_eq!(start().err().unwrap().kind(), io::ErrorKind::AlreadyExists);
    drop(h);
    assert_eq!(start().err().unwrap().kind(), io::ErrorKind::AlreadyExists);
}

#[test]
fn checkpoint_binds_record_holder_key_and_burned_incarnation() {
    use std::fs;
    use tidefs_delegation_rpc::{Holder, ReturnPermit};
    let k = KeyPair::generate().unwrap();
    let mut cp = CertificateParams::default();
    cp.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = cp.self_signed(&k).unwrap();
    let me = leaf(&ca, &k, ExtendedKeyUsagePurpose::ClientAuth);
    let other = leaf(&ca, &k, ExtendedKeyUsagePurpose::ClientAuth);
    let mut roots = RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let nz = |n| NonZeroU64::new(n).unwrap();
    let scope = Scope {
        pool: [1; 16],
        dataset: [2; 16],
        holder: [3; 16],
        incarnation: nz(1),
    };
    let dir = tempfile::tempdir().unwrap();
    let h = Holder::start(
        dir.path(),
        scope,
        roots.clone(),
        vec![me.cert.clone()],
        me.key.clone_key(),
    )
    .unwrap();
    let r = Recall {
        scope,
        grant: nz(2),
        correlation: nz(3),
        term: nz(1),
        config: nz(1),
    };
    let later = Recall {
        correlation: nz(4),
        term: nz(2),
        ..r.clone()
    };
    let recover = |scope, grant, who: &Leaf| {
        ReturnPermit::recover(
            dir.path(),
            scope,
            grant,
            roots.clone(),
            vec![who.cert.clone()],
            who.key.clone_key(),
        )
    };
    let saved = |scope, who: &Leaf| {
        ReturnPermit::recover_checkpoint(
            dir.path(),
            scope,
            roots.clone(),
            vec![who.cert.clone()],
            who.key.clone_key(),
        )
    };
    assert!(saved(scope, &me).is_err());
    assert!(recover(scope, r.grant, &me).is_err());
    let old = h.recall(&r).unwrap().unwrap();
    old.checkpoint().unwrap();
    assert_eq!(recover(scope, r.grant, &me).unwrap().binding().0, &r);
    let p = h.recall(&later).unwrap().unwrap();
    p.checkpoint().unwrap();
    p.checkpoint().unwrap();
    assert!(old.checkpoint().is_err());
    let replay = recover(scope, r.grant, &me).unwrap();
    assert_eq!(replay.binding().0, &later);
    assert!(replay.checkpoint().is_err());
    assert_eq!(saved(scope, &me).unwrap().binding(), replay.binding());
    assert!(saved(scope, &other).is_err());
    assert!(recover(scope, nz(5), &me).is_err());
    assert!(recover(scope, r.grant, &other).is_err());
    let next = Recall {
        correlation: nz(later.correlation.get() + 1),
        term: nz(later.term.get() + 1),
        ..later.clone()
    };
    assert!(p.renew_checkpoint(next.clone()).is_err());
    assert!(replay.renew_checkpoint(later.clone()).is_err());
    assert!(replay.renew_checkpoint(Recall { grant: nz(5), ..next.clone() }).is_err());
    assert!(replay.renew_checkpoint(Recall {
        scope: Scope { incarnation: nz(2), ..scope }, ..next.clone()
    }).is_err());
    let renewed = replay.renew_checkpoint(next.clone()).unwrap();
    assert_eq!(renewed.binding(), recover(scope, r.grant, &me).unwrap().binding());
    assert_eq!(renewed.binding().0, &next);
    assert!(p.checkpoint().is_err());
    let entries = || fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().path());
    let slot = entries()
        .find(|p| p.extension().unwrap() == "returned")
        .unwrap();
    let once = entries()
        .find(|p| p.extension().unwrap() == "once")
        .unwrap();
    let raw = fs::read(&slot).unwrap();
    assert_eq!(raw.len(), 140);
    for i in [0, 20, 36, 52, 60, 68, 76, 84, 100, 108, 139] {
        let mut b = raw.clone();
        b[i] ^= 1;
        fs::write(&slot, b).unwrap();
        assert!(recover(scope, r.grant, &me).is_err(), "offset {i}");
    }
    let mut extra = raw.clone();
    extra.push(0);
    for bad in [&raw[..139], extra.as_slice()] {
        fs::write(&slot, bad).unwrap();
        assert!(recover(scope, r.grant, &me).is_err());
    }
    fs::write(&slot, &raw).unwrap();
    let second = Scope {
        incarnation: nz(2),
        ..scope
    };
    let _other = Holder::start(
        dir.path(),
        second,
        roots.clone(),
        vec![me.cert.clone()],
        me.key.clone_key(),
    )
    .unwrap();
    let other_slot = entries()
        .find(|p| p.extension().unwrap() == "once" && p != &once)
        .unwrap()
        .with_extension("returned");
    fs::copy(slot, other_slot).unwrap();
    assert!(recover(second, r.grant, &me).is_err());
    assert!(saved(second, &me).is_err());
    fs::remove_file(once).unwrap();
    assert!(recover(scope, r.grant, &me).is_err());
}

#[cfg(unix)]
#[test]
#[ignore = "requires an unprivileged owner on a filesystem enforcing POSIX directory modes"]
fn visible_checkpoint_rejects_an_older_retry_before_directory_sync() {
    use std::{fs, os::unix::fs::PermissionsExt};
    use tidefs_delegation_rpc::{Holder, ReturnPermit};

    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::default().self_signed(&key).unwrap();
    let chain = || vec![cert.der().clone()];
    let secret = || rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into();
    let dir = tempfile::tempdir().unwrap();
    let scope = Scope {
        pool: [1; 16],
        dataset: [2; 16],
        holder: [3; 16],
        incarnation: NonZeroU64::MIN,
    };
    let h = Holder::start(dir.path(), scope, RootCertStore::empty(), chain(), secret()).unwrap();
    let recover = || {
        ReturnPermit::recover_checkpoint(
            dir.path(),
            scope,
            RootCertStore::empty(),
            chain(),
            secret(),
        )
    };
    let r = Recall {
        scope,
        grant: NonZeroU64::MIN,
        correlation: NonZeroU64::new(3).unwrap(),
        term: NonZeroU64::MIN,
        config: NonZeroU64::MIN,
    };
    let later = Recall {
        grant: NonZeroU64::new(2).unwrap(),
        correlation: NonZeroU64::new(5).unwrap(),
        ..r.clone()
    };
    let old = h.recall(&r).unwrap().unwrap();
    old.checkpoint().unwrap();
    let new = h.recall(&later).unwrap().unwrap();

    // Write + search permit a rename and reads by known name, but not the
    // directory open for the final sync. This is not a simulated power cut.
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300)).unwrap();
    let first = new.checkpoint();
    let visible = recover();
    let equal_retry = new.checkpoint();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(first.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(visible.unwrap().binding(), new.binding());
    assert_eq!(
        equal_retry.unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );

    // Even after repair the old permit must not replace the visible one.
    let stale = old.checkpoint();
    assert_eq!(
        recover().unwrap().binding(),
        new.binding(),
        "older permit overwrote the visible checkpoint"
    );
    assert_eq!(stale.unwrap_err().kind(), io::ErrorKind::InvalidData);
    new.checkpoint().unwrap();
    assert_eq!(recover().unwrap().binding(), new.binding());
}
