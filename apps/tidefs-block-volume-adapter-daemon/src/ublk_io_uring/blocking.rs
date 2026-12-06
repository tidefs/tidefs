// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::retirement::{decide, Action};
use super::{squeue, InflightOp, UblkIoUringDispatcher, UblkIoUringDispatcherError as Error};

// A panic must not unwind through a live kernel borrow. Disarm only when no
// request was published, the exact CQE arrived, or the unconsumed SQ was closed.
struct Published;
impl Drop for Published {
    fn drop(&mut self) {
        std::process::abort()
    }
}
impl Published {
    fn retired(self) {
        std::mem::forget(self);
    }
}

impl UblkIoUringDispatcher {
    /// # Safety
    /// The entry must be one-shot; any data it references must remain borrowed
    /// for the entire call. The private ring has no SQPOLL or other submitter.
    pub(super) unsafe fn run_blocking(
        &mut self,
        op: InflightOp,
        entry: squeue::Entry,
    ) -> Result<usize, Error> {
        let tag = self.blocking_tag()?;
        let ring = self.ring.as_mut().ok_or(Error::RingClosed)?;
        self.inflight.insert(tag, op);
        let borrow = Published;
        // SAFETY: the guard cannot unwind past publication with a live borrow.
        if unsafe { ring.submission().push(&entry.user_data(tag)) }.is_err() {
            borrow.retired();
            self.inflight.remove(&tag);
            return Err(Error::SubmissionQueueFull);
        }
        loop {
            let wait = ring.submit_and_wait(1);
            let receipt = ring.completion().next();
            if receipt.as_ref().is_some_and(|c| c.user_data() != tag) {
                std::process::abort();
            }
            let hard = wait
                .as_ref()
                .is_err_and(|e| e.kind() != std::io::ErrorKind::Interrupted);
            // Only inspect the SQ on error. With this sole SQE and exclusive,
            // non-SQPOLL submission, a still-pending head cannot advance again
            // unless we enter the ring. Closing it instead discards the SQE.
            let unconsumed = hard
                && receipt.is_none()
                && !ring.params().is_setup_sqpoll()
                && ring.submission().len() == 1;
            match decide(receipt.is_some(), hard, unconsumed) {
                Action::WaitAgain => continue,
                Action::Stop => {
                    eprintln!("tidefs: backing ring wait failed after consumption without a completion ({wait:?}); aborting to protect the outstanding borrow");
                    std::process::abort();
                }
                Action::CloseUnsubmitted => {
                    drop(self.ring.take());
                    borrow.retired();
                    self.inflight.remove(&tag);
                    return Err(match wait.unwrap_err().raw_os_error() {
                        Some(n) => Error::IoUringSubmitErrno(n),
                        None => Error::IoUringSubmitMissingErrno,
                    });
                }
                Action::Finish => {
                    borrow.retired();
                    let result = receipt.unwrap().result();
                    self.record_cqe(tag, result).expect("exclusive backing tag");
                    return usize::try_from(result).map_err(|_| Error::BackingStoreError(result));
                }
            }
        }
    }
}
