// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use std::collections::HashSet;

use tidefs_local_object_store::{ObjectKey, PayloadChecksum};

use crate::encoding::{
    decode_transaction_manifest_entry, decode_transaction_manifest_header, duplicate_manifest_key,
    root_authentication_digest_hasher, Decoder,
};
use crate::error::FileSystemError;
use crate::persistence::check_manifest_page_length;
use crate::records::RootCommitRecord;
use crate::root_authentication_wire::{
    MANIFEST_HEADER, MANIFEST_ROW_BYTES, ROOT_AUTHENTICATION_MANIFEST_DOMAIN,
};
use crate::types::{RootAuthenticationDigest, TransactionManifestEntry};
use crate::Result;

const MANIFEST: &str = "local filesystem transaction manifest";

#[derive(Debug)]
struct Transcript {
    checksum: PayloadChecksum,
    digest: blake3::Hasher,
    remaining: usize,
}

/// Hash one page per turn. Once the whole transcript matches, read each
/// page again against its saved digest and visit its rows in bounded turns.
/// Only one page body is resident; the page directory and exact duplicate
/// check still scale with the manifest.
#[derive(Debug)]
pub(super) struct PagedReclaimManifest {
    pages: Vec<ObjectKey>,
    digests: Vec<blake3::Hash>,
    expected: RootAuthenticationDigest,
    transcript: Option<Transcript>,
    next_page: usize,
    page: Vec<u8>,
    offset: usize,
    seen: HashSet<ObjectKey>,
}

impl PagedReclaimManifest {
    pub(super) fn new(
        length: usize,
        pages: impl Iterator<Item = ObjectKey>,
        expected: RootAuthenticationDigest,
    ) -> Self {
        Self {
            pages: pages.collect(),
            digests: Vec::new(),
            expected,
            transcript: Some(Transcript {
                checksum: PayloadChecksum::default(),
                digest: root_authentication_digest_hasher(
                    ROOT_AUTHENTICATION_MANIFEST_DOMAIN,
                    length as u64,
                ),
                remaining: length,
            }),
            next_page: 0,
            page: Vec::new(),
            offset: 0,
            seen: HashSet::new(),
        }
    }

    pub(super) fn is_complete(&self) -> bool {
        self.transcript.is_none() && self.next_page == self.pages.len() && self.page.is_empty()
    }

    /// The two passes deliberately revisit the same keys. A terminal from
    /// the digest pass must not supply bytes for the entry pass.
    #[cfg(target_os = "linux")]
    pub(super) fn request(&self) -> Option<(usize, bool, ObjectKey)> {
        if !self.page.is_empty() { return None; }
        Some((self.next_page, self.transcript.is_some(), *self.pages.get(self.next_page)?))
    }

    pub(super) fn read_next(
        &mut self,
        root: &RootCommitRecord,
        read: impl FnOnce(ObjectKey) -> Result<Option<Vec<u8>>>,
    ) -> Result<Option<ObjectKey>> {
        let index = self.next_page;
        let key = self.pages[index];
        let page = read(key)?.ok_or(FileSystemError::CorruptState {
            reason: "filesystem transaction manifest page is missing",
        })?;
        let digest = blake3::hash(&page);
        if let Some(transcript) = self.transcript.as_mut() {
            let last = index + 1 == self.pages.len();
            check_manifest_page_length(transcript.remaining, index == 0, last, page.len())?;
            if index == 0 {
                let mut decoder = Decoder::new(MANIFEST, &page);
                let (transaction, generation) = decode_transaction_manifest_header(&mut decoder)?;
                if transaction != root.transaction_id
                    || generation != root.generation
                    || decoder.read_u64()? != root.manifest_entry_count
                {
                    return Err(FileSystemError::CorruptState {
                        reason: "transaction manifest does not match root commit",
                    });
                }
            }
            transcript.checksum.update(&page);
            transcript.digest.update(&page);
            if last {
                if transcript.checksum.finish() != root.manifest_checksum {
                    return Err(FileSystemError::CorruptState {
                        reason: "transaction manifest checksum does not match root commit",
                    });
                }
                if transcript.digest.finalize().as_bytes() != &self.expected.as_bytes32() {
                    return Err(FileSystemError::CorruptState {
                        reason:
                            "transaction manifest digest does not match root authentication record",
                    });
                }
                self.transcript = None;
                self.next_page = 0;
            } else {
                transcript.remaining -= page.len();
                self.next_page += 1;
            }
            self.digests.push(digest);
            return Ok(None);
        }
        if digest != self.digests[index] {
            return Err(FileSystemError::CorruptState {
                reason: "transaction manifest page changed after reclaim authentication",
            });
        }
        self.offset = if index == 0 { MANIFEST_HEADER } else { 0 };
        self.page = page;
        self.next_page += 1;
        Ok(Some(key))
    }

    pub(super) fn entry(&self) -> Result<Option<TransactionManifestEntry>> {
        if self.page.is_empty() {
            return Ok(None);
        }
        let row = &self.page[self.offset..self.offset + MANIFEST_ROW_BYTES];
        let entry = decode_transaction_manifest_entry(&mut Decoder::new(MANIFEST, row))?;
        if self.seen.contains(&entry.object_key) {
            return Err(duplicate_manifest_key());
        }
        Ok(Some(entry))
    }

    pub(super) fn consume(&mut self, key: ObjectKey) {
        self.seen.insert(key);
        self.offset += MANIFEST_ROW_BYTES;
        if self.offset == self.page.len() {
            self.page = Vec::new();
        }
    }
}
