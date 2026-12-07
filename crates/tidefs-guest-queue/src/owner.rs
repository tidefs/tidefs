// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use core::marker::PhantomData;

// A fresh invariant lifetime per invocation keeps equal register triples from
// different queue owners distinct in safe Rust. No address or global counter.
type Brand<'q> = PhantomData<fn(&'q ()) -> &'q ()>;

/// One admission on one queue. A copy does not grant another admission.
#[derive(Clone, Copy)]
pub struct Ticket<'q> {
    raw: RawTicket,
    brand: Brand<'q>,
}

/// A single serialized lifetime register bank; this type cannot be cloned.
pub struct Queue<'q> {
    bank: Registers,
    brand: Brand<'q>,
}

/// Create the owner for one attachment. Keep this owner across stop and rebind;
/// its counters fail closed at `u64::MAX`. Guest requests cannot supply counters.
/// The result cannot carry a queue or ticket outside the callback.
///
/// ```compile_fail
/// use tidefs_guest_queue::with_queue;
/// let escaped = with_queue(8, |mut q| { q.bind(); q.admit(0).unwrap() });
/// ```
/// ```compile_fail
/// use tidefs_guest_queue::with_queue;
/// with_queue(8, |mut a| {
///     a.bind(); let t = a.admit(0).unwrap();
///     with_queue(8, |mut b| { b.bind(); b.admit(0); b.finish(t); });
/// });
/// ```
pub fn with_queue<R>(slots: u16, run: impl for<'q> FnOnce(Queue<'q>) -> R) -> R {
    run(Queue {
        bank: Registers::new(u64::MAX, slots),
        brand: PhantomData,
    })
}

impl<'q> Queue<'q> {
    const EMPTY: RawTicket = RawTicket {
        epoch: 0,
        serial: 0,
        head: 0,
    };

    /// After setup and authorization, start a new binding.
    pub fn bind(&mut self) -> bool {
        matches!(self.bank.apply(0, Self::EMPTY), RawReply::Accepted)
    }

    /// Reserve the one in-flight request. No new ticket on refusal.
    pub fn admit(&mut self, head: u16) -> Option<Ticket<'q>> {
        match self.bank.apply(
            1,
            RawTicket {
                head,
                ..Self::EMPTY
            },
        ) {
            RawReply::Issued(raw) => Some(Ticket {
                raw,
                brand: PhantomData,
            }),
            _ => None,
        }
    }

    /// Run one synchronous effect only while the matching ticket is active.
    /// Not a bounds check, buffer pin, or permission to schedule deferred work.
    pub fn with_access<R>(&mut self, t: Ticket<'q>, effect: impl FnOnce() -> R) -> Option<R> {
        if matches!(self.bank.apply(2, t.raw), RawReply::Accepted) {
            Some(effect())
        } else {
            None
        }
    }

    /// End the request, after synchronous completion or cancellation. The caller
    /// is responsible for making actual used-ring publication match that event.
    pub fn finish(&mut self, t: Ticket<'q>) -> bool {
        matches!(self.bank.apply(3, t.raw), RawReply::Accepted)
    }

    /// Close admission. This alone does not permit unmapping guest memory.
    pub fn stop(&mut self) -> bool {
        matches!(self.bank.apply(4, Self::EMPTY), RawReply::Accepted)
    }

    /// Once the last request has finished, retire the binding.
    pub fn acknowledge_stop(&mut self) -> bool {
        matches!(self.bank.apply(5, Self::EMPTY), RawReply::Accepted)
    }
}
