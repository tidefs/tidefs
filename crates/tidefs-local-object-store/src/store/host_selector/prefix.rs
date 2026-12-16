// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One coalesced append in a genesis raw span. This request cannot select a root.

use super::{invalid, HostSelector, PendingSeal, PreparedSelectorIo, LEN, PREFIX, PREFIX_PAIR, PREFIX_SIZE, SIZE};
use crate::store::{checked_record_range, checksum64, decode_header, raw_member_wire, raw_span,
    raw_span_wire, BlockStoreIdentity, LocalObjectStore, RawPositionedIo, RecordKind,
    BLOCK_DATA_FORMAT_HEADER_SIZE, BLOCK_DEVICE_DATA_REGION_OFFSET, POOL_LABEL_SIZE, RECORD_HEADER_LEN};
use rustix::fs::{fcntl_add_seals, fcntl_get_seals, fcntl_getfl, memfd_create, MemfdFlags, OFlags, SealFlags};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::path::Path;

fn max_bytes(pair: bool) -> usize {
    let framed = if pair { crate::pool::MAX_MAPPING_PAIR_PREPARE_BYTES } else { crate::pool::MAX_SHARED_PREPARE_BYTES };
    framed as usize + RECORD_HEADER_LEN
}
const SEALED: SealFlags = SealFlags::WRITE.union(SealFlags::SHRINK).union(SealFlags::GROW).union(SealFlags::SEAL);

impl HostSelector {
    pub(in crate::store) fn submit_prefix(&self, member: &File, plan: &PreparedSelectorIo,
        start: u64, receipt_at: u64, body: &[u8], pair: bool, credit: Option<&File>,
    ) -> io::Result<PendingSeal> {
        if !(RECORD_HEADER_LEN + 1..=max_bytes(pair)).contains(&body.len()) {
            return Err(invalid("prepared prefix length is out of bounds"));
        }
        let mut sealed = File::from(memfd_create("tidefs-prepared-prefix", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?);
        sealed.write_all(body)?;
        fcntl_add_seals(&sealed, SEALED)?;
        let mut frame = [0; PREFIX_SIZE];
        frame[..4].copy_from_slice(if pair { &PREFIX_PAIR } else { &PREFIX });
        frame[4..20].copy_from_slice(&plan.id.pool_guid);
        frame[20..36].copy_from_slice(&plan.id.device_guid);
        frame[36..36 + LEN].copy_from_slice(&plan.predecessor.encode(plan.id));
        frame[36 + LEN..SIZE].copy_from_slice(&plan.next.encode(plan.id));
        frame[SIZE..SIZE + 8].copy_from_slice(&start.to_le_bytes());
        frame[SIZE + 8..SIZE + 16].copy_from_slice(&receipt_at.to_le_bytes());
        frame[SIZE + 16..].copy_from_slice(&(body.len() as u64).to_le_bytes());
        if let Some(credit) = credit {
            self.send_request(super::RESERVED_LANE, &frame, &[member.as_fd(), self.import.as_fd(), sealed.as_fd(), credit.as_fd()])
        } else if self.has_credits() {
            Err(invalid("mounted host WRITE prefix lacks its pre-staging credit"))
        } else {
            self.send_request("write", &frame, &[member.as_fd(), self.import.as_fd(), sealed.as_fd()])
        }
    }
}

pub(super) struct PrefixRequest {
    selector: PreparedSelectorIo,
    start: u64,
    receipt_at: u64,
    len: usize,
    body: File,
}

impl PrefixRequest {
    pub(super) fn decode(selector: PreparedSelectorIo, wire: &[u8], body: File, pair: bool) -> io::Result<Self> {
        let start = u64::from_le_bytes(wire[..8].try_into().unwrap());
        let receipt_at = u64::from_le_bytes(wire[8..16].try_into().unwrap());
        let len = usize::try_from(u64::from_le_bytes(wire[16..].try_into().unwrap()))
            .map_err(|_| invalid("prepared prefix length overflow"))?;
        if !(RECORD_HEADER_LEN + 1..=max_bytes(pair)).contains(&len)
            || !fcntl_get_seals(&body)?.contains(SEALED)
            || body.metadata()?.len() != len as u64
            || selector.predecessor.receipt.is_none() || selector.predecessor.intent.is_some()
        {
            return Err(invalid("invalid sealed prefix or unsettled receipt"));
        }
        Ok(Self { selector, start, receipt_at, len, body })
    }

    pub(super) fn write_and_seal(self, member: &mut File) -> io::Result<()> {
        let phase = crate::pool::MappingPhase::start;
        let check = phase(true, "worker_prefix_validate");
        let access = fcntl_getfl(&*member)?;
        if access & OFlags::ACCMODE != OFlags::RDWR || access.intersects(OFlags::DIRECT) {
            return Err(invalid("prepared prefix requires the buffered read-write member"));
        }
        let data_end = member.seek(SeekFrom::End(0))?.checked_sub(POOL_LABEL_SIZE as u64)
            .ok_or_else(|| invalid("raw append member is too short"))?;
        let end = self.start.checked_add(self.len as u64).ok_or_else(|| invalid("raw prefix offset overflow"))?;
        if self.start < raw_span::DATA_START || end > data_end {
            return Err(invalid("prepared prefix is outside the raw data region"));
        }
        let mut identity = [0; BLOCK_DATA_FORMAT_HEADER_SIZE as usize];
        let once = RawPositionedIo::SingleAttempt;
        once.read_at(member, &mut identity, BLOCK_DEVICE_DATA_REGION_OFFSET)?;
        if raw_member_wire::decode(&identity).map_err(invalid)? != Some(self.selector.id) {
            return Err(invalid("prepared prefix does not match the member identity"));
        }
        verify_genesis_span(member, self.selector.id)?;
        let mut bytes = vec![0; self.len];
        self.body.read_exact_at(&mut bytes, 0)?;
        let tail = end - RECORD_HEADER_LEN as u64;
        self.validate_records(&bytes, tail)?;
        verify_guard(member, self.start)?;
        drop(check);
        let write = phase(true, "worker_prefix_write");
        self.selector.write_prepare_witness(member, Path::new("delegated member")).map_err(io::Error::other)?;
        once.write_at(member, &bytes, self.start)?;
        verify_guard(member, tail)?;
        drop(write);
        LocalObjectStore::hold_prepared_mapping_barrier().map_err(io::Error::other)?;
        {
            let _barrier = phase(true, "worker_prefix_barrier");
            once.sync_data(member)?;
        }
        verify_guard(member, tail)
    }

    // Accept only a contiguous run of Put frames ending in the exact
    // prepared canonical receipt. Neither this check nor a returned status
    // stands in for owner readback of every expected dependency.
    fn validate_records(&self, bytes: &[u8], tail: u64) -> io::Result<()> {
        let prior = self.selector.predecessor.receipt.unwrap().sequence;
        let mut previous = prior;
        let mut cursor = self.start;
        let mut canonical = false;
        while cursor < tail {
            let rel = (cursor - self.start) as usize;
            let header = bytes.get(rel..rel + RECORD_HEADER_LEN).ok_or_else(|| invalid("short prefix header"))?;
            let header = decode_header(header.try_into().unwrap(), 0, cursor).map_err(io::Error::other)?;
            let range = checked_record_range(header, 0, cursor).map_err(io::Error::other)?;
            if header.kind != RecordKind::Put || header.raw_window_epoch != 0 || range.end_offset > tail
                || if cursor == self.start { header.sequence <= prior } else { previous.checked_add(1) != Some(header.sequence) }
            {
                return Err(invalid("prepared prefix is not a contiguous genesis-span append"));
            }
            if cursor == self.receipt_at {
                let payload = &bytes[(range.payload_offset - self.start) as usize..(range.payload_end_offset - self.start) as usize];
                if range.end_offset != tail || header.key != crate::pool::canonical_root_receipt_key()
                    || !header.raw_receipt_prepared || header.raw_receipt_parent != Some(prior)
                    || header.compression_algorithm != 0 || header.payload_checksum != checksum64(payload)
                    || Some(LocalObjectStore::verified_raw_receipt_birth(header, payload).map_err(io::Error::other)?) != self.selector.next.receipt
                {
                    return Err(invalid("prepared prefix ends in a different receipt"));
                }
                canonical = true;
            } else if header.key == crate::pool::canonical_root_receipt_key() || header.raw_receipt_prepared || header.raw_receipt_parent.is_some() {
                return Err(invalid("unexpected canonical receipt in prepared prefix"));
            }
            previous = header.sequence;
            cursor = range.end_offset;
        }
        if !canonical || !bytes.ends_with(&[0; RECORD_HEADER_LEN]) {
            return Err(invalid("prepared prefix lacks its exact receipt or tail guard"));
        }
        Ok(())
    }
}

fn verify_guard(member: &File, offset: u64) -> io::Result<()> {
    let mut guard = [0xff; RECORD_HEADER_LEN];
    RawPositionedIo::SingleAttempt.read_at(member, &mut guard, offset)?;
    if guard != [0; RECORD_HEADER_LEN] { return Err(invalid("raw prefix tail guard changed")); }
    Ok(())
}

fn verify_genesis_span(member: &File, id: BlockStoreIdentity) -> io::Result<()> {
    let expected = raw_span_wire::Selector::GENESIS.encode(id);
    for offset in [raw_span::SELECTOR, raw_span::SELECTOR + raw_span::ALIGN] {
        let mut bytes = [0; raw_span_wire::SELECTOR_LEN];
        RawPositionedIo::SingleAttempt.read_at(member, &mut bytes, offset)?;
        if bytes != expected { return Err(invalid("raw prefix span changed")); }
    }
    Ok(())
}
