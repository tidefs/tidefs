// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{io_error, raw_span, BlockStoreIdentity, Result, StoreError};
use std::{fs::File, io, os::unix::fs::FileExt, path::Path};

const SLOTS: [u64; 2] = [raw_span::SLOTS_END, raw_span::SLOTS_END + raw_span::ALIGN];
pub(super) const DATA_START: u64 = SLOTS[1] + raw_span::ALIGN;
pub(crate) const LEN: usize = 80;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ReceiptBirth {
    pub sequence: u64,
    pub digest: [u8; 32],
}

impl ReceiptBirth {
    pub fn from_record(sequence: u64, parent: u64, roster_prepared: bool, payload: &[u8]) -> Self {
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:selected-receipt");
        hash.update(&sequence.to_le_bytes());
        hash.update(&parent.to_le_bytes());
        hash.update(&[u8::from(roster_prepared)]);
        hash.update(payload);
        Self { sequence, digest: *hash.finalize().as_bytes() }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Choice {
    generation: u64,
    receipt: Option<ReceiptBirth>,
}

impl Choice {
    const EMPTY: Self = Self { generation: 0, receipt: None };

    fn encode(self, id: BlockStoreIdentity) -> [u8; LEN] {
        let mut bytes = [0; LEN];
        bytes[..8].copy_from_slice(&self.generation.to_le_bytes());
        if let Some(birth) = self.receipt {
            bytes[8..16].copy_from_slice(&birth.sequence.to_le_bytes());
            bytes[16..48].copy_from_slice(&birth.digest);
        }
        let mut hash = blake3::Hasher::new_derive_key("tidefs:raw-member:canonical-receipt-choice");
        hash.update(&id.pool_guid);
        hash.update(&id.device_guid);
        hash.update(&bytes[..48]);
        bytes[48..].copy_from_slice(hash.finalize().as_bytes());
        bytes
    }

    fn decode(bytes: [u8; LEN], id: BlockStoreIdentity) -> Option<Self> {
        let generation = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let sequence = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
        let choice = Self {
            generation,
            receipt: (sequence != 0).then(|| ReceiptBirth {
                sequence,
                digest: bytes[16..48].try_into().unwrap(),
            }),
        };
        (choice.encode(id) == bytes && (generation != 0 || choice.receipt.is_none()))
            .then_some(choice)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Selection {
    id: BlockStoreIdentity,
    choice: Choice,
    repair_slot: Option<usize>,
}

pub(super) struct Activation {
    predecessor: Selection,
    next: Choice,
}

impl Activation {
    fn execute(&self, file: &File, path: &Path) -> Result<()> {
        let prior = self.predecessor.choice.encode(self.predecessor.id);
        let next = self.next.encode(self.predecessor.id);
        execute_pair(file, &prior, &next).map_err(|source| io_error("execute raw receipt selector pair", path, source))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn begin(&self, host: &crate::host_foreground_io::Client, file: &File) -> io::Result<crate::host_foreground_io::PendingWrite> {
        let mut bytes = [0; 2 * LEN];
        bytes[..LEN].copy_from_slice(&self.predecessor.choice.encode(self.predecessor.id));
        bytes[LEN..].copy_from_slice(&self.next.encode(self.predecessor.id));
        host.begin_selector_pair(file, &bytes)
    }

    pub(super) fn accept(self, selection: &mut Selection) -> Result<()> {
        if *selection != self.predecessor {
            return Err(invalid("raw receipt selector predecessor changed"));
        }
        selection.choice = self.next;
        Ok(())
    }
}

/// The two offsets are derived from the member format, never the request.
/// The provider has custody of the descriptor, not authority to pick bytes.
pub(crate) fn execute_pair(file: &File, prior: &[u8; LEN], next: &[u8; LEN]) -> io::Result<()> {
    for slot in 0..SLOTS.len() {
        verify_copy(file, slot, prior)?;
    }
    let generation = |bytes: &[u8; LEN]| u64::from_le_bytes(bytes[..8].try_into().unwrap());
    let next_generation = generation(next);
    if generation(prior).checked_add(1) != Some(next_generation) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "raw selector is not a successor"));
    }
    let first = (next_generation & 1) as usize;
    write_copy(file, first, next)?;
    write_copy(file, first ^ 1, next)?;
    verify_copy(file, first, next)
}

fn verify_copy(file: &File, slot: usize, expected: &[u8; LEN]) -> io::Result<()> {
    let mut observed = [0; LEN];
    if file.read_at(&mut observed, SLOTS[slot])? != LEN || &observed != expected {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "raw selector copy differs"));
    }
    Ok(())
}

fn write_copy(file: &File, slot: usize, bytes: &[u8; LEN]) -> io::Result<()> {
    file.write_all_at(bytes, SLOTS[slot])?;
    file.sync_data()?;
    verify_copy(file, slot, bytes)
}

impl Selection {
    pub fn initialize(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<()> {
        let empty = Choice::EMPTY.encode(id);
        for offset in SLOTS {
            file.write_all_at(&empty, offset)
                .map_err(|source| io_error("initialize raw receipt selector", path, source))?;
        }
        Ok(())
    }

    pub fn recover(file: &File, path: &Path, id: BlockStoreIdentity) -> Result<Self> {
        let mut read_error = None;
        let copies = SLOTS.map(|offset| {
            let mut bytes = [0; LEN];
            match file.read_exact_at(&mut bytes, offset) {
                Ok(()) => Choice::decode(bytes, id),
                Err(source) => {
                    read_error.get_or_insert(source);
                    None
                }
            }
        });
        let (choice, repair_slot) = match copies {
            [None, None] => return Err(match read_error {
                Some(source) => io_error("read raw receipt selector", path, source),
                None => invalid("no authenticated raw receipt selector"),
            }),
            [Some(a), None] => (a, Some(1)),
            [None, Some(b)] => (b, Some(0)),
            [Some(a), Some(b)] if a == b => (a, None),
            [Some(a), Some(b)] if a.generation.checked_add(1) == Some(b.generation) => (b, Some(0)),
            [Some(a), Some(b)] if b.generation.checked_add(1) == Some(a.generation) => (a, Some(1)),
            [Some(_), Some(_)] => return Err(invalid("raw receipt selector copies disagree")),
        };
        Ok(Self { id, choice, repair_slot })
    }

    pub const fn is_virgin(self) -> bool {
        self.choice.generation == 0 && self.choice.receipt.is_none()
    }

    pub const fn is_initial_publication(self) -> bool {
        self.choice.generation == 1 && self.choice.receipt.is_some()
    }

    pub const fn receipt(self) -> Option<ReceiptBirth> {
        self.choice.receipt
    }

    pub(super) const fn needs_repair(self) -> bool {
        self.repair_slot.is_some()
    }

    pub fn repair(&mut self, file: &File, path: &Path) -> Result<()> {
        if let Some(slot) = self.repair_slot {
            self.write_copy(file, path, slot, self.choice)?;
            self.repair_slot = None;
        }
        Ok(())
    }

    pub(super) fn plan(&self, receipt: Option<ReceiptBirth>) -> Result<Activation> {
        let generation = self.choice.generation.checked_add(1)
            .ok_or_else(|| invalid("raw receipt selector generation exhausted"))?;
        Ok(Activation { predecessor: *self, next: Choice { generation, receipt } })
    }

    pub fn activate(
        &mut self, file: &File, path: &Path, receipt: Option<ReceiptBirth>, host: &super::HostIo,
    ) -> Result<()> {
        let repair = self.needs_repair();
        self.repair(file, path)?;
        let activation = self.plan(receipt)?;
        #[cfg(target_os = "linux")]
        if !repair {
            if let Some(host) = host {
                // This first slice joins under the existing publisher. A
                // mounted continuation must replace the join before claiming
                // independent same-Pool progress.
                activation.begin(host, file).and_then(|pending| pending.wait())
                    .map_err(|source| io_error("execute hosted receipt selector pair", path, source))?;
                return activation.accept(self);
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (repair, host);
        activation.execute(file, path)?;
        activation.accept(self)
    }

    fn write_copy(&self, file: &File, path: &Path, slot: usize, choice: Choice) -> Result<()> {
        write_copy(file, slot, &choice.encode(self.id))
            .map_err(|source| io_error("publish raw receipt selector", path, source))
    }
}

fn invalid(reason: &'static str) -> StoreError {
    StoreError::InvalidOptions { reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_selection_handles_either_torn_copy_without_selecting_an_older_ack() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let file = disk.as_file();
        let path = disk.path();
        let id = BlockStoreIdentity { pool_guid: [0x12; 16], device_guid: [0x34; 16] };
        let old = ReceiptBirth { sequence: 12, digest: [0x12; 32] };
        let new = ReceiptBirth { sequence: 18, digest: [0x18; 32] };
        Selection::initialize(file, path, id).unwrap();
        let restore = || Selection::recover(file, path, id).unwrap();
        assert_eq!(restore().receipt(), None);
        assert!(Selection::recover(file, path, BlockStoreIdentity { device_guid: [0x35; 16], ..id }).is_err());
        restore().activate(file, path, Some(old), &None).unwrap();
        let erase = |slot: usize| file.write_all_at(&[0; LEN], SLOTS[slot]).unwrap();

        // The next generation writes slot 0 first; a failed write preserves 1.
        erase(0);
        assert_eq!(restore().receipt(), Some(old));
        restore().repair(file, path).unwrap();
        restore().write_copy(file, path, 0, Choice { generation: 2, receipt: Some(new) }).unwrap();
        assert_eq!(restore().receipt(), Some(new));
        erase(1);
        assert_eq!(restore().receipt(), Some(new));

        // Once both copies agree, losing either one cannot regress selection.
        restore().repair(file, path).unwrap();
        erase(0);
        assert_eq!(restore().receipt(), Some(new));
        restore().repair(file, path).unwrap();
        erase(1);
        assert_eq!(restore().receipt(), Some(new));
        restore().activate(file, path, None, &None).unwrap();
        erase(0);
        assert_eq!(restore().receipt(), None);
        erase(1);
        assert!(Selection::recover(file, path, id).is_err());
    }
}
