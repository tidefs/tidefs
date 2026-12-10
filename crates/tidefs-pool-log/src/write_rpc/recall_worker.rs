// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Cooperative recall service for one installed grant. There is no lease and
//! no clock transition that retires a holder, completes a use or proves release.
use super::*;
use tidefs_delegation_rpc::{GrantOffer, GrantWatch, Holder, Recall, ReturnPermit};
use tokio::time::{sleep_until, Instant};
const INTERVAL: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(2);
/// Evidence from the pinned release service, not a notification that the gate closed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleaseReceipt {
    pub recall: Recall,
    pub index: Nz,
}
// A terminal receipt retains no registration in the holder gate.
enum Observation<'a> {
    Active(GrantWatch<'a>),
    Reported(ReleaseReceipt),
}
/// Drive `run` concurrently with holder IO. Cancelling just that future leaves
/// the worker resumable, including its permit after an ambiguous return. Do not
/// discard the worker until the receipt is recorded if the receipt is needed.
pub struct RecallWorker<'a> {
    client: &'a Client,
    observation: Observation<'a>,
    permit: Option<ReturnPermit>,
    checkpointed: bool,
    saving: Option<tokio::task::JoinHandle<io::Result<()>>>,
    slot: u64,
    not_before: Instant,
    backoff: Duration,
}
impl Client {
    /// `first` is a hint in the discovered service roster, not a claim about leadership.
    pub fn recall_worker<'a>(
        &'a self,
        h: &'a Holder,
        offer: GrantOffer,
        first: u64,
    ) -> io::Result<RecallWorker<'a>> {
        self.peer(first)?;
        let (scope, leaf) = h.principal();
        if scope != offer.scope
            || (scope.pool, scope.dataset, leaf)
                != (self.domain.pool, self.domain.dataset, &self.leaf)
        {
            return Err(denied());
        }
        Ok(RecallWorker {
            client: self,
            observation: Observation::Active(
                h.watch(offer)
                    .map_err(|e| io::Error::other(format!("recall observer: {e:?}")))?,
            ),
            permit: None,
            checkpointed: false,
            saving: None,
            slot: first,
            not_before: Instant::now(),
            backoff: INTERVAL,
        })
    }
}
impl RecallWorker<'_> {
    pub async fn run(&mut self) -> ReleaseReceipt {
        loop {
            let watch = match &self.observation {
                Observation::Active(watch) => watch,
                Observation::Reported(done) => return done.clone(),
            };
            sleep_until(self.not_before).await;
            let id = self.slot;
            self.slot = self.client.route_slots(id).expect("validated starting slot")
                .nth(1).expect("at least two service routes");
            // Install retry state before the next await so cancelling a socket
            // call cannot discard a permit or cause a tight restart loop.
            self.not_before = Instant::now() + INTERVAL;
            let had_permit = self.permit.is_some();
            if let Some(p) = &self.permit {
                if !self.checkpointed {
                    // Keep the blocking job across cancellation of run().
                    let save = self.saving.get_or_insert_with(|| {
                        let p = p.clone();
                        tokio::task::spawn_blocking(move || p.checkpoint())
                    });
                    let saved = matches!(save.await, Ok(Ok(())));
                    self.saving = None;
                    if !saved {
                        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                        self.not_before = Instant::now() + self.backoff;
                        continue;
                    }
                    self.checkpointed = true;
                }
                if let Ok(index) = self.client.finish_return(id, p).await {
                    let done = ReleaseReceipt {
                        recall: p.binding().0.clone(),
                        index,
                    };
                    self.observation = Observation::Reported(done.clone());
                    self.permit = None;
                    return done;
                }
            }
            // An uncommitted old round may need renewal on the current leader.
            // If release actually committed but its ACK was lost, poll can find
            // no row. Keep the permit and retry the historical receipt anyway.
            match self
                .client
                .poll_recall(id, watch.holder(), watch.offer().serial)
                .await
            {
                Ok(RecallPoll::Ready(p)) => {
                    let r = p.binding().0;
                    if self.permit.as_ref().is_none_or(|old| {
                        let old = old.binding().0;
                        r.correlation > old.correlation
                            && r.term >= old.term
                            && r.config >= old.config
                    }) {
                        self.permit = Some(p);
                        self.checkpointed = false;
                        self.slot = id
                    }
                    self.backoff = INTERVAL;
                }
                Ok(RecallPoll::Draining | RecallPoll::NoRecall) => {
                    if !had_permit {
                        self.slot = id
                    }
                    self.backoff = INTERVAL;
                }
                Err(_) => {
                    self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                }
            }
            self.not_before = Instant::now() + self.backoff;
        }
    }
}
