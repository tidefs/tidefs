// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! A separate holder receives only its own key. The parent controls the last
//! application read and kills a voter, not the worker's polls or returns.
use super::*;
use tidefs_pool_log::write_rpc::QueueResult;

fn report(name: &str, text: String) {
    fs::write("report.tmp", text).unwrap();
    fs::rename("report.tmp", name).unwrap()
}
async fn report_from(path: &Path, ch: &mut Child) -> String {
    timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(s) = fs::read_to_string(path) {
                return s;
            }
            if let Some(status) = ch.try_wait().unwrap() {
                let log = fs::read_to_string(path.with_file_name("reader.log")).unwrap_or_default();
                panic!("holder exited before {path:?}: {status}\n{log}")
            }
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("holder report timed out")
}

#[test]
#[ignore = "private holder process for the automatic recall test"]
fn reader_worker() {
    assert_eq!(std::env::var("TIDEFS_TEST_AUTO_READER").as_deref(), Ok("1"));
    let mut input = std::io::stdin().lock();
    let mut roots = RootCertStore::empty();
    roots.add(get(&mut input).into()).unwrap();
    let cert: CertificateDer = get(&mut input).into();
    let key: PrivateKeyDer = PrivatePkcs8KeyDer::from(get(&mut input)).into();
    let peers = std::array::from_fn(|_| {
        peer(
            String::from_utf8(get(&mut input)).unwrap().parse().unwrap(),
            1,
            get(&mut input).into(),
        )
    });
    drop(input);
    let h = Holder::start(
        Path::new("."),
        reader_scope(),
        roots.clone(),
        vec![cert.clone()],
        key.clone_key(),
    )
    .unwrap();
    let client = Client::new(domain(), peers, roots, vec![cert], key).unwrap();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(hold_until_recalled(&h, &client));
}
async fn hold_until_recalled(h: &Holder, client: &Client) {
    let (id, offer) = timeout(Duration::from_secs(16), async {
        loop {
            for id in 1..=3 {
                match client.try_acquire(id, h, Access::Read, Nz::MIN).await {
                    Ok(TryGrant::Granted(o)) => return (id, o),
                    Ok(d) => panic!("reader: {d:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let cache = tidefs_delegation_rpc::VolumeCache::default();
    let staged = client
        .prepare_read(id, &cache, h, offer.serial, 0, 4)
        .await
        .unwrap();
    let mut w = client.recall_worker(h, offer, id).unwrap();
    assert!(client.recall_worker(h, offer, id).is_err());
    report("ready", format!("{id} {}", offer.serial));
    let application = async {
        loop {
            match h.begin(offer.serial, Access::Read) {
                Ok(u) => u.complete().unwrap(),
                Err(tidefs_delegation_rpc::GateError::Retired) => break,
                other => panic!("unexpected holder state: {:?}", other.err()),
            }
            sleep(Duration::from_millis(15)).await
        }
        report("closed", offer.serial.to_string());
        // Ordinary application completion signal only. There is deliberately no IPC
        // accepting a recall, instructing a poll, returning a permit or changing leader.
        tokio::task::spawn_blocking(|| {
            let mut b = [0];
            std::io::stdin().read_exact(&mut b).unwrap();
            assert_eq!(b, [1])
        })
        .await
        .unwrap();
        let mut dst = [0x55; 4];
        assert!(staged.publish(&mut dst).is_err());
        assert_eq!(dst, [0x55; 4]);
    };
    let (_, done) = timeout(Duration::from_secs(30), async {
        tokio::join!(application, w.run())
    })
    .await
    .unwrap();
    assert_eq!(done.recall.scope, offer.scope);
    assert_eq!(done.recall.grant, offer.serial);
    assert_eq!(w.run().await, done);
    report(
        "released",
        format!(
            "{} {} {}",
            offer.serial, done.recall.correlation, done.index
        ),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reader_worker_drains_pinned_read_and_delivers_return_after_leader_death() {
    let _exclusive = ELECTION_EXPERIMENT.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (roots, c, ca) = credentials();
    let mut trio = Trio::start(dir.path(), 1, &ca, &c);
    let d = dir.path().join("reader");
    fs::create_dir(&d).unwrap();
    let mut process = Worker(Some(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "process_trio::recall_worker::reader_worker",
            ])
            .env("TIDEFS_TEST_AUTO_READER", "1")
            .current_dir(&d)
            .stdin(Stdio::piped())
            .stdout(fs::File::create(d.join("reader.log")).unwrap())
            .spawn()
            .unwrap(),
    ));
    let ch = process.0.as_mut().unwrap();
    let pipe = ch.stdin.as_mut().unwrap();
    put(pipe, &ca);
    put(pipe, &c[7].cert);
    put(pipe, c[7].key.secret_der());
    for p in &trio.service {
        put(pipe, p.addr.to_string().as_bytes());
        put(pipe, &p.leaf)
    }
    pipe.flush().unwrap();
    let ready = report_from(&d.join("ready"), ch).await;
    let (id, grant) = ready.split_once(' ').unwrap();
    let id: u64 = id.parse().unwrap();
    let grant = grant.parse::<Nz>().unwrap();
    let wc = trio.client(&roots, &c[6]);
    let w = Holder::start(
        dir.path(),
        scope(),
        roots,
        vec![c[6].cert.clone()],
        c[6].key.clone_key(),
    )
    .unwrap();
    let QueueResult::Waiting(ticket) = wc.queue_writer(id, &w, Nz::MIN).await.unwrap() else {
        panic!("writer passed an active reader")
    };
    assert_eq!(report_from(&d.join("closed"), ch).await, grant.to_string());
    trio.workers[id as usize - 1].kill();
    let new = timeout(Duration::from_secs(16), async {
        loop {
            for slot in 1..=3 {
                if slot == id {
                    continue;
                }
                match wc.queue_writer(slot, &w, Nz::MIN).await {
                    Ok(QueueResult::Waiting(t)) if t == ticket => return slot,
                    Ok(d) => panic!("ticket did not survive reader drain: {d:?}"),
                    Err(_) => (),
                }
            }
            sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    ch.stdin.as_mut().unwrap().write_all(&[1]).unwrap();
    let result = report_from(&d.join("released"), ch).await;
    let r: Vec<u64> = result
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(r.len(), 3);
    assert_eq!(r[0], grant.get());
    assert!(r[1] >= ticket.get() && r[2] > r[1]);
    assert!(ch.wait().unwrap().success());
    let QueueResult::Granted(o) = wc.queue_writer(new, &w, Nz::MIN).await.unwrap() else {
        panic!("autonomous reader return did not unblock writer")
    };
    assert!(o.view.applied_index.get() > r[2]);
    let mut write = domain()
        .prepare_write(&w, o.serial, Nz::MIN, o.view.root_digest, 0, b"done")
        .unwrap();
    let ack = wc.write(new, write.request()).await.unwrap();
    let written = write.resolve(&ack).unwrap();
    assert_eq!(written.status, WriteStatus::Written);
    let mut dst = [0; 4];
    wc.read_writer(new, &w, o.serial, written.root, 0, &mut dst)
        .await
        .unwrap();
    assert_eq!(&dst, b"done");
}
