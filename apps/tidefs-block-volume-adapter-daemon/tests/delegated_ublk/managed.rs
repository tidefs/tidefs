// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::{
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
};
use tidefs_block_volume_adapter_daemon::delegated_device::ManagedEndpoint;

fn connect(path: &Path) -> UnixStream {
    let s = UnixStream::connect(path).unwrap();
    s.set_read_timeout(Some(WAIT)).unwrap();
    s.set_write_timeout(Some(WAIT)).unwrap();
    s
}
fn header(op: u8, block: u64) -> [u8; 9] {
    let mut h = [op; 9];
    h[1..].copy_from_slice(&block.to_le_bytes());
    h
}
fn operate(
    path: &Path,
    op: u8,
    block: u64,
    data: Option<&[u8; 4096]>,
) -> io::Result<Option<[u8; 4096]>> {
    let mut s = connect(path);
    s.write_all(&header(op, block))?;
    if let Some(data) = data {
        s.write_all(data)?;
    }
    let mut status = [0; 4];
    s.read_exact(&mut status)?;
    match (i32::from_le_bytes(status), op) {
        (0, 1) => {
            let mut observed = [0; 4096];
            s.read_exact(&mut observed)?;
            Ok(Some(observed))
        }
        (0, _) => Ok(None),
        (e, _) => Err(io::Error::from_raw_os_error(e)),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires explicit disposable Linux guest with ublk, io_uring and no existing exports"]
async fn socket_recall_closes_partial_client_before_handoff() {
    assert_eq!(std::env::var(ISOLATED).as_deref(), Ok("1"));
    assert!(possible().is_empty());
    let tmp = tempfile::tempdir().unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let old_name = tmp.path().join("old.sock");
    let new_name = tmp.path().join("new.sock");
    let group = cluster::Group::start(tmp.path()).await;
    let [(wc, h), (nc, n)] = &group.owners;
    let (id, TryGrant::Granted(o)) =
        exact(async |id| wc.try_acquire(id, h, Access::Write, Nz::MIN).await).await
    else {
        panic!("initial writer refused");
    };
    let endpoint = ManagedEndpoint::bind(old_name.clone()).unwrap();
    assert!(ManagedEndpoint::bind(old_name.clone()).is_err());
    let stop = Arc::new(AtomicBool::new(false));
    let srv = {
        let (wc, h, stop) = (wc.clone(), h.clone(), stop.clone());
        thread::spawn(move || endpoint.run_writer(&wc, &h, o, id, stop))
    };
    let payload: [u8; 4096] = std::array::from_fn(|i| (i / 19 % 251) as u8);
    assert!(operate(&old_name, 2, 5, Some(&payload)).unwrap().is_none());
    assert!(operate(&old_name, 3, 0, None).unwrap().is_none());
    assert_eq!(operate(&old_name, 1, 5, None).unwrap().unwrap(), payload);
    assert_eq!(
        operate(&old_name, 1, CANONICAL_BYTES / 4096, None)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EINVAL)
    );
    let [(minor, _)] = possible().try_into().expect("only the managed stub");
    assert!(owns(minor, std::process::id()));
    let control = OpenOptions::new()
        .read(true)
        .write(true)
        .open(CONTROL)
        .unwrap();
    let refusal =
        tidefs_block_volume_adapter_ublk_control_runtime::control_slot_guard::remove_unowned(
            control, minor,
        )
        .unwrap_err();
    assert_eq!(refusal.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(operate(&old_name, 1, 5, None).unwrap().unwrap(), payload);
    let mut partial = connect(&old_name);
    partial.write_all(&header(2, 5)).unwrap();
    partial.write_all(&[0xbb; 31]).unwrap();
    let (_, QueueResult::Waiting(ticket)) =
        exact(async |i| nc.queue_writer(i, n, Nz::MIN).await).await
    else {
        panic!("successor bypassed old socket");
    };
    let before = Instant::now();
    let result = tokio::task::spawn_blocking(move || srv.join().unwrap());
    timeout(WAIT, result).await.unwrap().unwrap().unwrap();
    assert!(
        before.elapsed() < Duration::from_secs(3),
        "partial client held the drain open"
    );
    assert!(!old_name.exists());
    assert!(possible().is_empty());
    // Keep the client alive, but the retired server must not accept anything
    // else or complete a partial operation after recall.
    let e = partial.read_exact(&mut [0; 4]).unwrap_err();
    assert!(matches!(
        e.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
    ));
    let (_, waiting) = exact(async |i| nc.queue_writer(i, n, Nz::MIN).await).await;
    assert_eq!(waiting, QueueResult::Waiting(ticket));
    let (_, RecallPoll::Ready(permit)) =
        exact(async |i| wc.poll_recall(i, h, o.serial).await).await
    else {
        panic!("pinned after joined consumer and safe stop");
    };
    let (_, returned) = exact(async |i| wc.finish_return(i, &permit).await).await;
    let (id, QueueResult::Granted(g)) = exact(async |i| nc.queue_writer(i, n, Nz::MIN).await).await
    else {
        panic!("successor did not advance");
    };
    assert!(g.view.applied_index > returned);
    let endpoint = ManagedEndpoint::bind(new_name.clone()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let srv = {
        let (nc, n, stop) = (nc.clone(), n.clone(), stop.clone());
        thread::spawn(move || endpoint.run_writer(&nc, &n, g, id, stop))
    };
    assert_eq!(operate(&new_name, 1, 5, None).unwrap().unwrap(), payload);
    stop.store(true, std::sync::atomic::Ordering::Release);
    timeout(
        WAIT,
        tokio::task::spawn_blocking(move || srv.join().unwrap()),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    assert!(possible().is_empty());
    assert!(!new_name.exists());
    let (_, permit) = exact(async |i| nc.prepare_return(i, n, g.serial).await).await;
    let permit = permit.unwrap();
    exact(async |i| nc.finish_return(i, &permit).await).await;
    println!("socket drained with partial client alive; successor read the exact committed block");
}
