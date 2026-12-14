// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One Pool control lane. It cannot admit or execute foreground bodies.
use std::{io::{self, Read, Write}, os::unix::net::UnixStream,
    sync::mpsc::{sync_channel, Receiver, SyncSender}, thread::{self, JoinHandle}};
use tidefs_pool_import::overwrite_arena::writer::{Publication, Published};

pub(super) type TreeControl = Control<Publication, Published>;

pub(super) struct Control<W, R> {
    pub(super) ready: UnixStream,
    issue: Option<SyncSender<W>>,
    result: Receiver<R>,
    worker: Option<JoinHandle<()>>,
}

impl<W: Send + 'static, R: Send + 'static> Control<W, R> {
    pub(super) fn start(execute: fn(W) -> R) -> io::Result<Self> {
        let (ready, mut wake) = UnixStream::pair()?;
        let (issue, work) = sync_channel::<W>(1);
        let (done, result) = sync_channel(1);
        let worker = thread::Builder::new().name("arena-publish".into()).spawn(move || {
            while let Ok(next) = work.recv() {
                if done.send(execute(next)).is_err() || wake.write_all(&[1]).is_err() { break; }
            }
        })?;
        Ok(Self { ready, issue: Some(issue), result, worker: Some(worker) })
    }

    pub(super) fn submit(&self, work: W) -> io::Result<()> {
        self.issue.as_ref().expect("live publisher lane").try_send(work)
            .map_err(|_| io::Error::other("arena publisher lost its only work slot"))
    }

    pub(super) fn collect(&mut self) -> io::Result<R> {
        let mut signal = [0];
        self.ready.read_exact(&mut signal)?;
        self.result.try_recv().map_err(|_| io::Error::other("arena publication notification has no result"))
    }

    pub(super) fn stop(&mut self) -> io::Result<Option<R>> {
        self.issue.take();
        if let Some(thread) = self.worker.take() {
            thread.join().map_err(|_| io::Error::other("arena publisher unwound"))?;
        }
        Ok(self.result.try_recv().ok())
    }
}

impl<W, R> Drop for Control<W, R> {
    fn drop(&mut self) {
        self.issue.take();
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}
