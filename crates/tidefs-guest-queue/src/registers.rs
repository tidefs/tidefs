// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use crate::ticket::allows_ticket;

#[derive(Clone, Copy)]
struct RawTicket {
    epoch: u64,
    serial: u64,
    head: u16,
}

enum RawReply {
    Denied,
    Accepted,
    Issued(RawTicket),
}

/// Private to one owner; no cloning or reconstruction from VMM input.
struct Registers {
    epoch: u64,
    serial: u64,
    head: u16,
    phase: u8,
    limit: u64,
    slots: u16,
}

impl Registers {
    fn new(limit: u64, slots: u16) -> Self {
        Self {
            epoch: 0,
            serial: 0,
            head: 0,
            phase: 0,
            limit,
            slots,
        }
    }

    fn apply(&mut self, op: u8, t: RawTicket) -> RawReply {
        match (self.phase, op) {
            (0, 0) if self.epoch < self.limit => {
                self.epoch += 1;
                self.serial = 0;
                self.head = 0;
                self.phase = 1;
            }
            (1, 1) if self.serial < self.limit && t.head < self.slots => {
                self.serial += 1;
                self.head = t.head;
                self.phase = 2;
                return RawReply::Issued(RawTicket {
                    epoch: self.epoch,
                    serial: self.serial,
                    head: self.head,
                });
            }
            (2 | 3, 2 | 3) => {
                if !allows_ticket(
                    self.phase,
                    self.epoch,
                    self.serial,
                    self.head,
                    t.epoch,
                    t.serial,
                    t.head,
                ) {
                    return RawReply::Denied;
                }
                if op == 3 {
                    self.phase = if self.phase == 2 { 1 } else { 4 };
                    self.head = 0;
                }
            }
            (1, 4) => {
                self.phase = 4;
                self.head = 0;
            }
            (2, 4) => self.phase = 3,
            (4, 5) => {
                self.phase = 0;
                self.head = 0;
            }
            _ => return RawReply::Denied,
        }
        RawReply::Accepted
    }
}
