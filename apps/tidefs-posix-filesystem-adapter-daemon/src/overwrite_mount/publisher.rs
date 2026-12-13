// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One Pool control lane. It cannot admit or execute foreground bodies.
use std::{io::{self, Read, Write}, os::unix::net::UnixStream,
    sync::mpsc::{sync_channel, Receiver, SyncSender}, thread::{self, JoinHandle}};
use tidefs_pool_import::overwrite_arena::writer::{Publication, Published};

pub(super) struct Control {
    pub(super) ready: UnixStream,
    issue: Option<SyncSender<Publication>>,
    result: Receiver<Published>,
    worker: Option<JoinHandle<()>>,
}

impl Control {
    pub(super) fn start() -> io::Result<Self> {
        let (ready, mut wake) = UnixStream::pair()?;
        let (issue, work) = sync_channel::<Publication>(1);
        let (done, result) = sync_channel(1);
        let worker = thread::Builder::new().name("arena-publish".into()).spawn(move || {
            while let Ok(next) = work.recv() {
                if done.send(next.run()).is_err() || wake.write_all(&[1]).is_err() { break; }
            }
        })?;
        Ok(Self { ready, issue: Some(issue), result, worker: Some(worker) })
    }

    pub(super) fn submit(&self, work: Publication) -> io::Result<()> {
        self.issue.as_ref().expect("live publisher lane").try_send(work)
            .map_err(|_| io::Error::other("arena publisher lost its only work slot"))
    }

    pub(super) fn collect(&mut self) -> io::Result<Published> {
        let mut signal = [0];
        self.ready.read_exact(&mut signal)?;
        self.result.try_recv().map_err(|_| io::Error::other("arena publication notification has no result"))
    }

    pub(super) fn stop(&mut self) -> io::Result<Option<Published>> {
        self.issue.take();
        if let Some(thread) = self.worker.take() {
            thread.join().map_err(|_| io::Error::other("arena publisher unwound"))?;
        }
        Ok(self.result.try_recv().ok())
    }
}

impl Drop for Control {
    fn drop(&mut self) { let _ = self.stop(); }
}
