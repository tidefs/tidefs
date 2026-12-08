// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use tidefs_block_volume_adapter_daemon::delegated_device::run_member_read_device;
use tidefs_local_member::{DatasetId, LocalPool, MemberIdentity, MemberReader, LABEL_AREA_BYTES};
use tidefs_pool_log::VOLUME_BYTES;

// Construct matching *content*, not authority. The harness explicitly arranges
// for the member's write generation to equal the committed frame version.
fn recovered(dir: &Path, o: GrantOffer, version: u64) -> MemberReader {
    let id = MemberIdentity {
        pool: o.scope.pool,
        member: [13; 16],
    };
    let data = DatasetId(o.scope.dataset);
    let path = dir.join(format!("member-{version}"));
    let mut p = LocalPool::create_new(&path, id, 2 * LABEL_AREA_BYTES + 512 * 4096).unwrap();
    let mut gen = p
        .create_volume(data, VOLUME_BYTES)
        .unwrap()
        .generation
        .get();
    assert!(
        gen < version && version < 64,
        "unexpected test write index {version}"
    );
    while gen + 1 < version {
        let next = p.write_volume(data, 0, &[0]).unwrap().generation.get();
        assert_eq!(next, gen + 1);
        gen = next;
    }
    assert_eq!(
        p.write_volume(data, 7 * 4096, &pattern())
            .unwrap()
            .generation
            .get(),
        version
    );
    drop(p);
    MemberReader::open(&path, id).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated guest: recovered member and three voters serving an owned kernel device"]
async fn committed_map_selects_member_and_recall_waits_for_consumer() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let dir = tempfile::tempdir().unwrap();
    let group = Group::inline_reader_fixture(dir.path()).await;
    let [(rc, r), (wc, w)] = &group.owners;
    let (id, offer, written) = grant_reader_at(&group).await;
    let data = DatasetId(offer.scope.dataset);
    let member = recovered(dir.path(), offer, written.get());
    let stale = recovered(dir.path(), offer, written.get() + 1);
    let current = member.recover_pool(0).unwrap();
    let stale = stale.recover_pool(0).unwrap();
    let map = current.volume_projection(data).unwrap();
    let other = stale.volume_projection(data).unwrap();
    assert_eq!(
        current.read_volume(data, 0, VOLUME_BYTES as usize).unwrap(),
        stale.read_volume(data, 0, VOLUME_BYTES as usize).unwrap()
    );
    assert_eq!(map.digest(), offer.view.root_digest);
    assert_ne!(other.digest(), map.digest());
    let cache = VolumeCache::default();
    let spec = |offer| ReaderDevice {
        client: rc,
        holder: r,
        cache: &cache,
        offer,
        first: id,
    };
    let (deleted, wait) = mpsc::channel();
    let (confirm, until) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let signal = stop.clone();
    thread::scope(|s| {
        let service = s.spawn(move || {
            // Neither a different map nor a matching but uninstalled offer
            // can start the kernel queue or reach consumer confirmation.
            let edited = GrantOffer {
                view: tidefs_delegation_rpc::BoundView {
                    root_digest: other.digest(),
                    ..offer.view
                },
                ..offer
            };
            for (proposal, kind) in [
                (offer, io::ErrorKind::InvalidInput),
                (edited, io::ErrorKind::PermissionDenied),
            ] {
                let err = run_member_read_device(spec(proposal), &other, signal.clone(), || {
                    panic!("refused attachment reached confirmation")
                })
                .unwrap_err();
                assert_eq!(err.kind(), kind, "{err}");
                assert!(possible().is_empty());
            }
            run_member_read_device(spec(offer), &map, signal, || {
                deleted.send(()).map_err(io::Error::other)?;
                until.recv_timeout(WAIT).map_err(io::Error::other)
            })
        });
        // Request shutdown even if a consumer assertion unwinds before recall.
        struct Stop(Arc<AtomicBool>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _stop = Stop(stop);
        let (minor, fd) = open_owned_direct_except(std::process::id(), false, None);
        let mut block = Aligned([0x55; 4096]);
        fd.read_exact_at(&mut block.0, 0).unwrap();
        assert_eq!(block.0, [0; 4096]);
        fd.read_exact_at(&mut block.0, 7 * 4096).unwrap();
        assert_eq!(block.0, pattern());
        drop(fd);
        let seq = Nz::new(2).unwrap();
        let ticket = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let QueueResult::Waiting(ticket) = wc.queue_writer(id, w, seq).await.unwrap()
                else {
                    panic!("writer bypassed member reader")
                };
                wait.recv_timeout(WAIT).unwrap();
                assert!(possible().is_empty());
                assert!(rc
                    .prepare_return(id, r, offer.serial)
                    .await
                    .unwrap()
                    .is_none());
                assert_eq!(
                    wc.queue_writer(id, w, seq).await.unwrap(),
                    QueueResult::Waiting(ticket)
                );
                ticket
            })
        });
        confirm.send(()).unwrap();
        service.join().unwrap().unwrap();
        println!("member generation {written}, read grant {}, ublkb{minor}: hole and final block verified; writer ticket {ticket} waited through deletion",offer.serial);
    });
    let permit = rc
        .prepare_return(id, r, offer.serial)
        .await
        .unwrap()
        .unwrap();
    rc.finish_return(id, &permit).await.unwrap();
    assert!(matches!(
        wc.queue_writer(id, w, Nz::new(2).unwrap()).await.unwrap(),
        QueueResult::Granted(_)
    ));
}
