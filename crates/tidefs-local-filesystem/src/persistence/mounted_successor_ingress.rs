// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;
use std::path::{Path, PathBuf};

pub(super) const LATER: u64 = 6;
const SIZE: usize = 64 << 10;
const GUARD: &[u8] = b"unchanged across both selections";

fn later_bytes() -> Vec<u8> {
    (0..SIZE).map(|i| ((i % 251) ^ (i / 4096)) as u8).collect()
}

struct WriteTicket {
    fh: u64,
    abort: AbortHandle,
    reply: ReplyWrite,
    bytes: Vec<u8>,
    prepared: bool,
}

pub(super) struct Ingress {
    pub(super) socket: UnixDatagram,
    pub(super) inode: InodeId,
    area: PathBuf,
    record: InodeRecord,
    page: u64,
    used: bool,
    first_selected: bool,
    pending: Option<WriteTicket>,
}

impl Ingress {
    pub(super) fn arm(&self) -> io::Result<()> {
        std::fs::write(self.area.join("armed"), format!("{}\n", self.page))
    }

    pub(super) fn admit(&mut self, req: &Request<'_>, fh: u64, bytes: &[u8], reply: ReplyWrite) {
        if self.used || bytes.len() != SIZE {
            return reply.error(libc::EBUSY);
        }
        self.used = true; // One lease and one connected response for the fixture's lifetime.
        let ticket = WriteTicket {
            fh,
            abort: req.abort_handle().expect("test receiver tracks write interrupts"),
            reply,
            bytes: bytes.to_vec(),
            prepared: false,
        };
        match self.socket.send(&ticket.bytes) {
            Ok(SIZE) => self.pending = Some(ticket),
            _ => ticket.reply.error(libc::EIO),
        }
    }

    pub(super) fn receive(&mut self) -> io::Result<()> {
        let mut response = [0; 33];
        let len = self.socket.recv(&mut response)?;
        let Some(ticket) = &mut self.pending else { return Ok(()); };
        if ticket.prepared {
            return Ok(());
        }
        if len != 32 || response[..32] != *blake3::hash(&ticket.bytes).as_bytes() {
            self.pending.take().unwrap().reply.error(libc::EIO);
            return Ok(());
        }
        ticket.prepared = true;
        std::fs::write(self.area.join("prepared"), b"whole request checked by owner")
    }

    pub(super) fn first_settled(&mut self, selected: bool) {
        self.first_selected = selected;
        if !selected {
            if let Some(ticket) = self.pending.take() {
                let error = if ticket.abort.is_aborted() { libc::EINTR } else { libc::EIO };
                ticket.reply.error(error);
            }
        }
    }

    pub(super) fn advance(&mut self, owner: &SharedPoolDatasetOwner, handles: &BTreeMap<u64, u64>) {
        let Some(ticket) = &self.pending else { return; };
        if ticket.abort.is_aborted() {
            return self.pending.take().unwrap().reply.error(libc::EINTR);
        }
        if !self.first_selected || !ticket.prepared {
            return;
        }
        let ticket = self.pending.take().unwrap();
        if handles.get(&ticket.fh) != Some(&LATER) {
            return ticket.reply.error(libc::ESTALE);
        }
        let current = owner.borrow().inode(self.inode).unwrap();
        if current.data_version != self.record.data_version || current.size != self.record.size
            || current.nlink != self.record.nlink || current.kind() != self.record.kind()
        {
            return ticket.reply.error(libc::ESTALE);
        }
        match owner.write_open_handle(self.inode, &mut 0, false, &ticket.bytes,
                tidefs_inode_attributes::timestamp::TimestampPolicy::Noatime) {
            Ok(()) => ticket.reply.written(SIZE as u32),
            Err(error) => { eprintln!("successor admission failed: {error}"); ticket.reply.error(libc::EIO); }
        }
    }
}

fn open(area: &Path, import: &mut PoolImportOwner, policy: RecoveryPolicy) -> LocalFileSystem {
    let options = StoreOptions::default();
    let access = if policy == RecoveryPolicy::ReadOnly { AdmittedPoolOpen::ReadOnly } else { AdmittedPoolOpen::Writable };
    let pool = import.open_mounted_pool(area, &options, access).unwrap();
    let mut fs = LocalFileSystem::open_mounted_on_pool(
        pool, "root", options, Default::default(), RootAuthenticationKey::demo_key(), policy,
    ).unwrap();
    fs.stop_background_scheduler();
    fs
}

fn wait_for(area: &Path, name: &str) {
    let deadline = Instant::now() + WAIT;
    while !area.join(name).exists() {
        assert!(Instant::now() < deadline, "no {name}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "requires /dev/fuse, disposable mount namespace, worker, and reclaim hold"]
fn mounted_successor_cut_owner() {
    let area = PathBuf::from(std::env::var_os("TIDEFS_TEST_RECLAIM_HOLD").unwrap());
    assert!(area.is_absolute() && area.read_dir().unwrap().next().is_none());
    let mount = area.join("mount");
    std::fs::create_dir(&mount).unwrap();
    let member = area.join("member.img");
    std::fs::File::create(&member).unwrap().set_len(64 << 20).unwrap();
    let devices = std::slice::from_ref(&member);
    let locks = area.join("locks");
    let mut initial = LocalFileSystem::open_with_block_devices(
        &area, devices, StoreOptions::default(), RootAuthenticationKey::demo_key(),
    ).unwrap();
    initial.close_mounted().unwrap();
    drop(initial);
    pool_export(devices, &locks, false).unwrap();
    let mut import = pool_import_owned_for_filesystem_mount(devices, &locks, false).unwrap();
    let mut fs = open(&area, &mut import, RecoveryPolicy::default());
    let sync_inode = fs.create_file("/sync", 0o640).unwrap().inode_id;
    fs.write_file("/sync", 0, &OLD).unwrap();
    let later = fs.create_file("/later", 0o640).unwrap();
    let later_inode = later.inode_id;
    fs.create_file("/guard", 0o640).unwrap();
    fs.write_file("/guard", 0, GUARD).unwrap();
    fs.sync_all().unwrap();
    fs.set_auto_commit(false).unwrap();
    fs.enable_idle_reclaim();
    let mut queue = BPlusTreeReclaimQueue::new();
    queue.insert(entry(1));
    let keyspace = fs.object_keyspace();
    let pending = reclaim_persistence::pending_checkpoint(&fs.store, keyspace, &queue)
        .unwrap().unwrap();
    pending.persist(&mut fs.store, keyspace).unwrap();
    *fs.filesystem.reclaim_queue.lock().unwrap() = queue;
    let reclaim_persistence::PendingQueue::Paged { pages, .. } = pending else { unreachable!() };
    let page = fs.store.pool().raw_primary_store().location_of(pages[0].0).unwrap().record_offset;
    let before = fs.store.pool().raw_canonical_selection().unwrap();
    let fs = SharedPoolDatasetOwner::new(fs);
    let socket = UnixDatagram::bind(std::env::var_os("TIDEFS_INGRESS_CLIENT").unwrap()).unwrap();
    socket.connect(std::env::var_os("TIDEFS_INGRESS_WORKER").unwrap()).unwrap();
    socket.set_nonblocking(true).unwrap();
    let (wake, notify) = UnixDatagram::pair().unwrap();
    let lane = PreparationLane::new_notifying(move || { let _ = notify.send(&[1]); }).unwrap();
    let (settled, selection) = mpsc::sync_channel(1);
    let (cleanup_events, _events) = mpsc::channel();
    let (refused_truncate, _refused) = mpsc::sync_channel(1);
    let fixture = ReclaimMount {
        fs: fs.clone(), read_inode: sync_inode, sync_inode, parked: None, wake,
        import: Arc::new(import), budget: WorkerBudget::new(Some(1)), lane,
        hold_collection: None, settled, interrupted: None, next_fh: LATER,
        handles: BTreeMap::new(), lookups: BTreeMap::new(), cleanup: Vec::new(),
        cleanup_events, refused_truncate,
        successor: Some(Ingress { inode: later_inode, socket, area: area.clone(),
            record: later, page, used: false, first_selected: false, pending: None }),
    };
    let mut session = fuser::Session::new(fixture, &mount, &[]).unwrap();
    let session = thread::spawn(move || session.run_with_test_receive_gate(ReclaimMount::wait));
    let mut a = std::fs::OpenOptions::new().write(true).open(mount.join("sync")).unwrap();
    let mut b = std::fs::OpenOptions::new().write(true).open(mount.join("later")).unwrap();
    a.write_all(&NEW).unwrap();
    let (done_a, a_reply) = mpsc::sync_channel(1);
    let save_a = thread::spawn(move || { done_a.send(a.sync_all()).unwrap(); std::mem::forget(a); });
    wait_for(&area, "held");
    let writes = fs.borrow().store.pool().stats().total_write_ops;
    let (done_b, b_reply) = mpsc::sync_channel(1);
    let write_b = thread::spawn(move || {
        assert_eq!(b.write(&later_bytes()).unwrap(), SIZE);
        done_b.send(()).unwrap();
        b
    });
    let worker_hold = std::env::var_os("TIDEFS_INGRESS_HOLD").map(PathBuf::from);
    if let Some(hold) = &worker_hold {
        wait_for(hold, "worker-held");
    } else {
        wait_for(&area, "prepared");
    }
    {
        let owner = fs.borrow();
        assert_eq!(owner.store.pool().raw_canonical_selection(), Some(before));
        assert_eq!(owner.store.pool().stats().total_write_ops, writes);
        assert!(!owner.has_buffered_file_state(later_inode));
        assert_eq!(owner.inode(later_inode).unwrap().size, 0);
    }
    assert!(matches!(a_reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(b_reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(matches!(selection.try_recv(), Err(mpsc::TryRecvError::Empty)));
    std::fs::write(area.join("held-verified"), b"no new placement, selection or reply").unwrap();
    wait_for(&area, "release");
    a_reply.recv_timeout(WAIT).unwrap().unwrap();
    selection.recv_timeout(WAIT).unwrap().unwrap();
    let first = fs.borrow().store.pool().raw_canonical_selection().unwrap();
    assert_ne!(first, before);
    if let Some(hold) = &worker_hold {
        assert!(!hold.join("release-worker").exists() && !area.join("prepared").exists());
        assert!(matches!(b_reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        {
            let owner = fs.borrow();
            assert!(!owner.has_buffered_file_state(later_inode));
            assert_eq!(owner.inode(later_inode).unwrap().size, 0);
        }
        std::fs::write(area.join("first-only"), b"A fsync returned while B waits for worker").unwrap();
    }
    b_reply.recv_timeout(WAIT).unwrap();
    save_a.join().unwrap();
    let b = write_b.join().unwrap();
    {
        let owner = fs.borrow();
        assert_eq!(owner.store.pool().raw_canonical_selection(), Some(first));
        assert!(owner.has_buffered_file_state(later_inode));
    }
    std::fs::write(area.join("first-acked"), b"A fsync and B write").unwrap();
    wait_for(&area, "sync-later");
    b.sync_all().unwrap();
    std::fs::write(area.join("both-acked"), b"A and B fsync").unwrap();
    // The supervisor kills this process without any FUSE close or export.
    session.join().unwrap().unwrap();
    std::mem::forget(b);
}

#[test]
#[ignore = "cold verifier for the disposable mounted successor process cuts"]
fn mounted_successor_cut_reopen() {
    let area = PathBuf::from(std::env::var_os("TIDEFS_TEST_RECLAIM_HOLD").unwrap());
    let devices = [area.join("member.img")];
    let writable = std::env::var_os("TIDEFS_INGRESS_WRITABLE").is_some();
    let policy = if writable { RecoveryPolicy::default() } else { RecoveryPolicy::ReadOnly };
    let mut import = pool_import_owned_for_filesystem_mount(&devices, &area.join("locks"), !writable).unwrap();
    let mut fs = open(&area, &mut import, policy);
    let mode = std::env::var("TIDEFS_INGRESS_CUT").unwrap();
    assert_eq!(fs.read_file("/sync").unwrap(), if mode == "held-verified" { OLD } else { NEW });
    assert_eq!(fs.read_file("/later").unwrap(), if mode == "both-acked" { later_bytes() } else { vec![] });
    assert_eq!(fs.read_file("/guard").unwrap(), GUARD);
    eprintln!("{mode}: exact A/B/guard on cold {} owner", if writable { "writable" } else { "read-only" });
    fs.close_selected_filesystem(false).unwrap();
    drop(fs);
    import.export().unwrap();
}

#[test]
#[ignore = "fixed-width external worker for the disposable successor fixture"]
fn mounted_successor_cut_worker() {
    let endpoint = std::env::var_os("TIDEFS_INGRESS_WORKER").unwrap();
    let socket = UnixDatagram::bind(endpoint).unwrap();
    let mut request = vec![0; SIZE + 1];
    // One whole-request slot, shared without a mount-specific worker or any
    // member, handle, version or publication capability.
    loop {
        let (len, from) = socket.recv_from(&mut request).unwrap();
        assert_eq!(len, SIZE);
        if let Some(hold) = std::env::var_os("TIDEFS_INGRESS_HOLD").map(PathBuf::from) {
            std::fs::write(hold.join("worker-held"), b"whole request received, completion held").unwrap();
            wait_for(&hold, "release-worker");
        }
        let digest = blake3::hash(&request[..len]);
        let from = from.as_pathname().unwrap();
        assert_eq!(socket.send_to(digest.as_bytes(), from).unwrap(), 32);
        eprintln!("external worker prepared {len} bytes for {}", from.display());
    }
}
