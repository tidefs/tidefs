// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Allocation-free input to the keyed ordinary filesystem root authenticator.

// Keep this module independent of the userspace types and the hash provider.
// A native consumer must obtain the authorized key separately and verify the
// exact selected dataset root before it uses either dependency digest.
#[allow(dead_code)] // Userspace feeds its streaming hasher directly.
pub(crate) const TRANSCRIPT_BYTES: usize = DOMAIN.len() + 142;
const DOMAIN: &[u8] = b"tidefs.local-filesystem.root-authentication.bound-manifest-root";

pub const FILESYSTEM_FORMAT_VERSION: u16 = 6;
pub const FILESYSTEM_ROOT_SLOT_COUNT: u64 = 4;
pub const ROOT_AUTHENTICATION_RECORD_VERSION: u16 = 1;
pub const ROOT_AUTHENTICATION_ALGORITHM_SUITE_ID: u16 = 1;
pub const ROOT_AUTHENTICATION_POLICY_EPOCH: u64 = 1;

pub const FILESYSTEM_TRANSACTION_OBJECT_PREFIX: &str = "tidefs.local-filesystem.v1.transaction";
pub(crate) const ROOT_AUTHENTICATION_SUPERBLOCK_DOMAIN: &[u8] =
    b"tidefs.local-filesystem.root-authentication.superblock.v1";
pub(crate) const ROOT_AUTHENTICATION_MANIFEST_DOMAIN: &[u8] =
    b"tidefs.local-filesystem.root-authentication.manifest.v1";
pub const FILESYSTEM_INTENT_LOG_OBJECT_PREFIX: &str = "tidefs.local-filesystem.v1.intent-log";
pub(crate) const INTENT_HEAD_NAME: &[u8] = b"tidefs.local-filesystem.v1.intent-log/head";
pub const INTENT_LOG_MAGIC_BYTES: [u8; 8] = *b"VFSILOG1";
/// Version 3 binds a data intent to the committed root and inode predecessor.
pub const INTENT_LOG_ENTRY_VERSION: u16 = 3;
pub(crate) const KIND_SYNC_WRITE_RANGE: u8 = 1;

pub(crate) fn intent_object_name<const N: usize>(lane: &[u8], entry: u64) -> [u8; N] {
    let prefix = FILESYSTEM_INTENT_LOG_OBJECT_PREFIX.as_bytes();
    let start = prefix.len() + lane.len();
    assert!(start + 16 == N);
    let mut name = [0; N];
    name[..prefix.len()].copy_from_slice(prefix);
    name[prefix.len()..start].copy_from_slice(lane);
    write_content_hex(&mut name, start, entry);
    name
}

pub(crate) fn intent_entry_name(entry: u64) -> [u8; 60] {
    intent_object_name(b"/entry/", entry)
}

pub(crate) fn intent_data_name(entry: u64) -> [u8; 59] {
    intent_object_name(b"/data/", entry)
}

pub(crate) const SYNC_RANGE_INTENT_BYTES: usize = 101;
// Bounds of the ordinary native in-place overwrite lane, not the general
// userspace intent log or part of the serialized format.
pub(crate) const ORDINARY_SYNC_RANGE_BYTES: usize = 4096;
pub(crate) const ORDINARY_SYNC_RANGE_ENTRIES: usize = 32;
pub(crate) const INTENT_KIND_OFFSET: usize = 52;

pub(crate) struct SyncRangeIntent {
    pub(crate) entry: u64,
    pub(crate) timestamp: u64,
    pub(crate) root: [u64; 3],
    pub(crate) inode: u64,
    pub(crate) offset: u64,
    pub(crate) length: u64,
    pub(crate) digest: u64,
    pub(crate) base: u64,
    pub(crate) generation: u64,
}

/// Check the exact standalone record shape; the caller checks ancestry and payload.
pub(crate) fn decode_sync_range_intent(bytes: &[u8]) -> Option<SyncRangeIntent> {
    let bytes: &[u8; SYNC_RANGE_INTENT_BYTES] = bytes.try_into().ok()?;
    if bytes[..8] != INTENT_LOG_MAGIC_BYTES
        || bytes[8..10] != INTENT_LOG_ENTRY_VERSION.to_le_bytes()
        || bytes[10..12] != [0, 0]
        || bytes[INTENT_KIND_OFFSET] != KIND_SYNC_WRITE_RANGE
    {
        return None;
    }
    let field = |at: usize| Some(u64::from_le_bytes(bytes[at..at + 8].try_into().ok()?));
    Some(SyncRangeIntent {
        entry: field(12)?,
        timestamp: field(20)?,
        root: [field(28)?, field(36)?, field(44)?],
        inode: field(53)?,
        offset: field(61)?,
        length: field(69)?,
        digest: field(77)?,
        base: field(85)?,
        generation: field(93)?,
    })
}

/// Encode the existing synchronous range record without an allocator.
pub(crate) fn sync_range_intent(
    entry: u64,
    timestamp: u64,
    root: [u64; 3],
    range: [u64; 4],
    generations: [u64; 2],
) -> [u8; SYNC_RANGE_INTENT_BYTES] {
    let mut out = [0; SYNC_RANGE_INTENT_BYTES];
    out[..8].copy_from_slice(&INTENT_LOG_MAGIC_BYTES);
    out[8..10].copy_from_slice(&INTENT_LOG_ENTRY_VERSION.to_le_bytes());
    for (field, value) in out[12..52]
        .chunks_exact_mut(8)
        .zip([entry, timestamp].into_iter().chain(root))
    {
        field.copy_from_slice(&value.to_le_bytes());
    }
    out[INTENT_KIND_OFFSET] = KIND_SYNC_WRITE_RANGE;
    for (field, value) in out[53..]
        .chunks_exact_mut(8)
        .zip(range.into_iter().chain(generations))
    {
        field.copy_from_slice(&value.to_le_bytes());
    }
    out
}

pub(crate) const INODE_MAGIC: [u8; 8] = *b"VFSINOD1";
pub(crate) const DIRECTORY_MAGIC: [u8; 8] = *b"VFSDIRS1";
pub(crate) const INODE_PAGE_MAGIC: [u8; 8] = *b"VFSIPAGE";
pub(crate) const INODE_PAGE_MAX: usize = 16 * 1024;
pub(crate) const INODE_PAGE_COUNT_MAX: usize = 64;
pub(crate) const DIRECTORY_INLINE: u16 = 1;
pub(crate) const DIRECTORY_INDEXED: u16 = 2;
pub(crate) const DIRECTORY_INLINE_MAX: usize = 1024;
pub(crate) const DIRECTORY_INLINE_RETURN: usize = DIRECTORY_INLINE_MAX / 2;
pub(crate) const DIRECTORY_PAGE_MAX: usize = 4096;
pub(crate) const DIRECTORY_LEAF_MAX: usize = DIRECTORY_PAGE_MAX - 64;
pub(crate) const DIRECTORY_MAX_HEIGHT: u8 = 64;
pub(crate) const DIRECTORY_PAGE_MAGIC: [u8; 8] = *b"VFSDPAGE";
pub(crate) const DIRECTORY_PAGE_DOMAIN: &[u8] = b"tidefs:filesystem:directory-page";
pub(crate) const SUPERBLOCK_MAGIC: [u8; 8] = *b"VLFSHEAD";
pub(crate) const TRANSACTION_MANIFEST_MAGIC: [u8; 8] = *b"VLFSPLAN";
pub const FORMAT_VERSION_EXTENSION_MAGIC_BYTES: [u8; 8] = *b"VFSFMTV1";
pub(crate) const MANIFEST_PAGE_MAGIC: &[u8; 8] = b"VLFSMPG1";
pub(crate) const MANIFEST_MAX_PAGE: usize = 256 * 1024;
pub(crate) const MANIFEST_MIN_PAGE: usize = 64 * 1024;
pub(crate) const MANIFEST_INLINE_BYTES: usize = 2 * MANIFEST_MAX_PAGE;
pub(crate) const MANIFEST_HEADER: usize = 36;
pub(crate) const MANIFEST_ROW_BYTES: usize = 44;
pub(crate) const MANIFEST_REF_BYTES: usize = 16;
pub(crate) const MANIFEST_MARKER_HEADER: usize = 16;

pub(crate) const fn transaction_object_name<const N: usize>(
    transaction: u64,
    suffix: &[u8],
) -> [u8; N] {
    let prefix = FILESYSTEM_TRANSACTION_OBJECT_PREFIX.as_bytes();
    let mut name = [0; N];
    assert!(N == prefix.len() + 1 + 16 + suffix.len());
    let mut i = 0;
    while i < prefix.len() {
        name[i] = prefix[i];
        i += 1;
    }
    name[i] = b'/';
    i += 1;
    let mut j = 0;
    while j < 16 {
        name[i + j] = b"0123456789abcdef"[((transaction >> (60 - j * 4)) & 15) as usize];
        j += 1;
    }
    i += 16;
    j = 0;
    while j < suffix.len() {
        name[i + j] = suffix[j];
        j += 1;
    }
    name
}

const INODE_DIGITS: usize = FILESYSTEM_TRANSACTION_OBJECT_PREFIX.len() + 1 + 16 + b"/inode/".len();
const INODE_NAME_LEN: usize = INODE_DIGITS + 16;

pub(crate) fn inode_name(transaction: u64, inode: u64) -> [u8; INODE_NAME_LEN] {
    let mut name = transaction_object_name(transaction, b"/inode/0000000000000000");
    write_content_hex(&mut name, INODE_DIGITS, inode);
    name
}

const DIRECTORY_DIGITS: usize =
    FILESYSTEM_TRANSACTION_OBJECT_PREFIX.len() + 1 + 16 + b"/directory/".len();
const DIRECTORY_NAME_LEN: usize = DIRECTORY_DIGITS + 16;

pub(crate) fn directory_name(transaction: u64, inode: u64) -> [u8; DIRECTORY_NAME_LEN] {
    let mut name = transaction_object_name(transaction, b"/directory/0000000000000000");
    write_content_hex(&mut name, DIRECTORY_DIGITS, inode);
    name
}

pub(crate) fn directory_header(layout: u16, inode: u64, version: u64, len: u64) -> [u8; 36] {
    let mut out = [0; 36];
    out[..8].copy_from_slice(&DIRECTORY_MAGIC);
    out[8..10].copy_from_slice(&FILESYSTEM_FORMAT_VERSION.to_le_bytes());
    out[10..12].copy_from_slice(&layout.to_le_bytes());
    out[12..20].copy_from_slice(&inode.to_le_bytes());
    out[20..28].copy_from_slice(&version.to_le_bytes());
    out[28..].copy_from_slice(&len.to_le_bytes());
    out
}

pub(crate) fn directory_entry_fields(inode: u64, generation: u64, kind: u32) -> [u8; 20] {
    let mut out = [0; 20];
    out[..8].copy_from_slice(&inode.to_le_bytes());
    out[8..16].copy_from_slice(&generation.to_le_bytes());
    out[16..].copy_from_slice(&kind.to_le_bytes());
    out
}

pub(crate) const fn superblock_name(transaction: u64) -> [u8; 66] {
    transaction_object_name(transaction, b"/superblock")
}

pub(crate) const fn manifest_name(transaction: u64) -> [u8; 64] {
    transaction_object_name(transaction, b"/manifest")
}

pub(crate) fn page_name(manifest_key: &[u8; 32], index: u64) -> [u8; 48] {
    let mut name = [0; 48];
    name[..8].copy_from_slice(MANIFEST_PAGE_MAGIC);
    name[8..40].copy_from_slice(manifest_key);
    name[40..].copy_from_slice(&index.to_le_bytes());
    name
}

pub const FILESYSTEM_CONTENT_OBJECT_PREFIX: &str = "tidefs.local-filesystem.v1.content";
pub const CONTENT_INLINE_CHECKSUM_ENCODING_VERSION: u16 = 1;
pub(crate) const CONTENT_MAGIC: [u8; 8] = *b"VFSDATA1";
pub(crate) const CONTENT_MANIFEST_MAGIC: [u8; 8] = *b"VFSCMAN1";
pub(crate) const CONTENT_MANIFEST_SPARSE_MAGIC: [u8; 8] = *b"VFSCMAN2";
pub(crate) const CONTENT_CHUNK_MAGIC: [u8; 8] = *b"VFSCHNK1";
const HEX_WIDTH: usize = 16;
const CONTENT_INODE_START: usize = FILESYSTEM_CONTENT_OBJECT_PREFIX.len() + 1;
const CONTENT_VERSION_START: usize = CONTENT_INODE_START + HEX_WIDTH + 2;
const CONTENT_NAME_LEN: usize = CONTENT_VERSION_START + HEX_WIDTH;
const CONTENT_CHUNK_SEPARATOR: &[u8] = b"/chunk/";
const CONTENT_CHUNK_START: usize = CONTENT_NAME_LEN + CONTENT_CHUNK_SEPARATOR.len();
const CONTENT_CHUNK_NAME_LEN: usize = CONTENT_CHUNK_START + HEX_WIDTH;

const fn content_name_template<const N: usize>() -> [u8; N] {
    let mut name = [0; N];
    let prefix = FILESYSTEM_CONTENT_OBJECT_PREFIX.as_bytes();
    let mut i = 0;
    while i < prefix.len() {
        name[i] = prefix[i];
        i += 1;
    }
    name[CONTENT_INODE_START - 1] = b'/';
    name[CONTENT_VERSION_START - 2] = b'/';
    name[CONTENT_VERSION_START - 1] = b'v';
    if N == CONTENT_CHUNK_NAME_LEN {
        let mut i = 0;
        while i < CONTENT_CHUNK_SEPARATOR.len() {
            name[CONTENT_NAME_LEN + i] = CONTENT_CHUNK_SEPARATOR[i];
            i += 1;
        }
    }
    name
}

fn write_content_hex(name: &mut [u8], start: usize, mut value: u64) {
    const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";
    for digit in name[start..start + HEX_WIDTH].iter_mut().rev() {
        *digit = LOWER_HEX[(value & 0xf) as usize];
        value >>= 4;
    }
}

pub(crate) fn content_name(inode: u64, version: u64) -> [u8; CONTENT_NAME_LEN] {
    let mut name = const { content_name_template::<CONTENT_NAME_LEN>() };
    write_content_hex(&mut name, CONTENT_INODE_START, inode);
    write_content_hex(&mut name, CONTENT_VERSION_START, version);
    name
}

pub(crate) fn chunk_name(inode: u64, version: u64, index: u64) -> [u8; CONTENT_CHUNK_NAME_LEN] {
    let mut name = const { content_name_template::<CONTENT_CHUNK_NAME_LEN>() };
    write_content_hex(&mut name, CONTENT_INODE_START, inode);
    write_content_hex(&mut name, CONTENT_VERSION_START, version);
    write_content_hex(&mut name, CONTENT_CHUNK_START, index);
    name
}

pub(crate) const ROOT_COMMIT_MAGIC: [u8; 8] = *b"VFSROOT1";
pub(crate) const ROOT_COMMIT_RESERVED: u16 = 0;
pub(crate) const AUTH_MAGIC: [u8; 8] = *b"VFSRATH1";

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum FrameError {
    FutureVersion(u16),
    Invalid(&'static str),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Authentication {
    pub record_version: u16,
    pub algorithm_suite: u16,
    pub policy_epoch: u64,
    pub superblock_digest: [u8; 32],
    pub manifest_digest: [u8; 32],
    pub code: [u8; 32],
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Commit {
    pub slot: u64,
    pub transaction: u64,
    pub generation: u64,
    pub next_inode: u64,
    pub inode_count: u64,
    pub superblock_checksum: u64,
    pub manifest_checksum: u64,
    pub manifest_entries: u64,
    pub authentication: Option<Authentication>,
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N], FrameError> {
    let (front, tail) = bytes
        .split_at_checked(N)
        .ok_or(FrameError::Invalid("record ended early"))?;
    *bytes = tail;
    Ok(front.try_into().unwrap())
}

impl Commit {
    /// Feed the existing root record to an allocator-independent sink.
    pub(crate) fn encode(&self, mut write: impl FnMut(&[u8])) {
        write(&ROOT_COMMIT_MAGIC);
        write(&FILESYSTEM_FORMAT_VERSION.to_le_bytes());
        write(&ROOT_COMMIT_RESERVED.to_le_bytes());
        for field in [
            self.slot,
            self.transaction,
            self.generation,
            self.next_inode,
            self.inode_count,
            self.superblock_checksum,
            self.manifest_checksum,
            self.manifest_entries,
        ] {
            write(&field.to_le_bytes());
        }
        if let Some(auth) = &self.authentication {
            write(&AUTH_MAGIC);
            write(&auth.record_version.to_le_bytes());
            write(&auth.algorithm_suite.to_le_bytes());
            write(&auth.policy_epoch.to_le_bytes());
            write(&auth.superblock_digest);
            write(&auth.manifest_digest);
            write(&auth.code);
        }
    }

    // Classify old authentication-less records as before. They may decode
    // for offline inspection, but cannot authorize a recovery or mount.
    pub(crate) fn decode(mut bytes: &[u8]) -> Result<Self, FrameError> {
        if take(&mut bytes)? != ROOT_COMMIT_MAGIC {
            return Err(FrameError::Invalid("magic bytes do not match"));
        }
        let version = u16::from_le_bytes(take(&mut bytes)?);
        if version > FILESYSTEM_FORMAT_VERSION {
            return Err(FrameError::FutureVersion(version));
        }
        if version != FILESYSTEM_FORMAT_VERSION {
            return Err(FrameError::Invalid("unsupported format version"));
        }
        if u16::from_le_bytes(take(&mut bytes)?) != ROOT_COMMIT_RESERVED {
            return Err(FrameError::Invalid("reserved field is non-zero"));
        }
        let slot = u64::from_le_bytes(take(&mut bytes)?);
        if slot >= FILESYSTEM_ROOT_SLOT_COUNT {
            return Err(FrameError::Invalid(
                "root slot is outside the root-slot ring",
            ));
        }
        let transaction = u64::from_le_bytes(take(&mut bytes)?);
        let generation = u64::from_le_bytes(take(&mut bytes)?);
        let next_inode = u64::from_le_bytes(take(&mut bytes)?);
        let inode_count = u64::from_le_bytes(take(&mut bytes)?);
        let superblock_checksum = u64::from_le_bytes(take(&mut bytes)?);
        let (manifest_checksum, manifest_entries) = if bytes.is_empty() {
            (0, 0)
        } else {
            (
                u64::from_le_bytes(take(&mut bytes)?),
                u64::from_le_bytes(take(&mut bytes)?),
            )
        };
        let authentication = if bytes.is_empty() {
            None
        } else {
            if take(&mut bytes)? != AUTH_MAGIC {
                return Err(FrameError::Invalid("magic bytes do not match"));
            }
            Some(Authentication {
                record_version: u16::from_le_bytes(take(&mut bytes)?),
                algorithm_suite: u16::from_le_bytes(take(&mut bytes)?),
                policy_epoch: u64::from_le_bytes(take(&mut bytes)?),
                superblock_digest: take(&mut bytes)?,
                manifest_digest: take(&mut bytes)?,
                code: take(&mut bytes)?,
            })
        };
        if !bytes.is_empty() {
            return Err(FrameError::Invalid("trailing bytes after record"));
        }
        Ok(Self {
            slot,
            transaction,
            generation,
            next_inode,
            inode_count,
            superblock_checksum,
            manifest_checksum,
            manifest_entries,
            authentication,
        })
    }
}

impl Commit {
    #[allow(dead_code)] // Only the kernel uses the decoded wire record directly.
    pub(crate) fn transcript<'a>(&self, auth: &'a Authentication) -> RootTranscript<'a> {
        RootTranscript {
            format_version: FILESYSTEM_FORMAT_VERSION,
            record_version: auth.record_version,
            algorithm_suite: auth.algorithm_suite,
            policy_epoch: auth.policy_epoch,
            slot: self.slot,
            transaction: self.transaction,
            generation: self.generation,
            next_inode: self.next_inode,
            inode_count: self.inode_count,
            superblock_checksum: self.superblock_checksum,
            manifest_checksum: self.manifest_checksum,
            manifest_entries: self.manifest_entries,
            superblock_digest: &auth.superblock_digest,
            manifest_digest: &auth.manifest_digest,
        }
    }
}

pub(crate) struct RootTranscript<'a> {
    pub format_version: u16,
    pub record_version: u16,
    pub algorithm_suite: u16,
    pub policy_epoch: u64,
    pub slot: u64,
    pub transaction: u64,
    pub generation: u64,
    pub next_inode: u64,
    pub inode_count: u64,
    pub superblock_checksum: u64,
    pub manifest_checksum: u64,
    pub manifest_entries: u64,
    pub superblock_digest: &'a [u8; 32],
    pub manifest_digest: &'a [u8; 32],
}

impl RootTranscript<'_> {
    pub(crate) fn feed(&self, mut update: impl FnMut(&[u8])) {
        update(DOMAIN);
        update(&self.format_version.to_le_bytes());
        update(&self.record_version.to_le_bytes());
        update(&self.algorithm_suite.to_le_bytes());
        update(&self.policy_epoch.to_le_bytes());
        update(&self.slot.to_le_bytes());
        update(&self.transaction.to_le_bytes());
        update(&self.generation.to_le_bytes());
        update(&self.next_inode.to_le_bytes());
        update(&self.inode_count.to_le_bytes());
        update(&self.superblock_checksum.to_le_bytes());
        update(&self.manifest_checksum.to_le_bytes());
        update(&self.manifest_entries.to_le_bytes());
        update(self.superblock_digest);
        update(self.manifest_digest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durable_dependency_names() {
        let tx = 0x0012_3456_789a_bcde;
        assert_eq!(
            &superblock_name(tx),
            b"tidefs.local-filesystem.v1.transaction/00123456789abcde/superblock"
        );
        assert_eq!(
            &manifest_name(tx),
            b"tidefs.local-filesystem.v1.transaction/00123456789abcde/manifest"
        );
        let page = page_name(&[0x5a; 32], 0x0102_0304_0506_0708);
        assert_eq!(&page[..8], b"VLFSMPG1");
        assert_eq!(&page[8..40], &[0x5a; 32]);
        assert_eq!(&page[40..], &[8, 7, 6, 5, 4, 3, 2, 1]);
    }

    #[test]
    fn directory_records_retain_existing_bytes() {
        let tx = 0x0012_3456_789a_bcde;
        let ino = 0x0102_0304_0506_0708;
        assert_eq!(
            &directory_name(tx, ino),
            b"tidefs.local-filesystem.v1.transaction/00123456789abcde/directory/0102030405060708"
        );
        let mut header = b"VFSDIRS1\x06\0\x01\0".to_vec();
        for field in [ino, tx, 3] {
            header.extend_from_slice(&field.to_le_bytes());
        }
        assert_eq!(
            directory_header(DIRECTORY_INLINE, ino, tx, 3),
            header.as_slice()
        );
        header[10] = 2;
        assert_eq!(
            directory_header(DIRECTORY_INDEXED, ino, tx, 3),
            header.as_slice()
        );
        assert_eq!(
            directory_entry_fields(ino, tx, 1),
            [8, 7, 6, 5, 4, 3, 2, 1, 0xde, 0xbc, 0x9a, 0x78, 0x56, 0x34, 0x12, 0, 1, 0, 0, 0]
        );
    }

    #[test]
    fn commit_frame_retains_error_and_legacy_boundaries() {
        let mut frame = b"VFSROOT1\x06\0\0\0".to_vec();
        for value in [3u64, 13, 14, 15, 16, 17, 18, 19] {
            frame.extend(value.to_le_bytes());
        }
        frame.extend(b"VFSRATH1\x01\0\x01\0\x01\0\0\0\0\0\0\0");
        frame.extend([0x61; 32]);
        frame.extend([0x62; 32]);
        frame.extend([0x63; 32]);
        assert_eq!(frame.len(), 192);
        for cut in 0..frame.len() {
            match cut {
                60 => {
                    let old = Commit::decode(&frame[..cut]).unwrap();
                    assert_eq!((old.manifest_checksum, old.manifest_entries), (0, 0));
                    assert_eq!(old.authentication, None);
                }
                76 => {
                    let old = Commit::decode(&frame[..cut]).unwrap();
                    assert_eq!((old.manifest_checksum, old.manifest_entries), (18, 19));
                    assert_eq!(old.authentication, None);
                }
                _ => assert_eq!(
                    Commit::decode(&frame[..cut]),
                    Err(FrameError::Invalid("record ended early"))
                ),
            }
        }
        assert_eq!(
            Commit::decode(&frame).unwrap(),
            Commit {
                slot: 3,
                transaction: 13,
                generation: 14,
                next_inode: 15,
                inode_count: 16,
                superblock_checksum: 17,
                manifest_checksum: 18,
                manifest_entries: 19,
                authentication: Some(Authentication {
                    record_version: 1,
                    algorithm_suite: 1,
                    policy_epoch: 1,
                    superblock_digest: [0x61; 32],
                    manifest_digest: [0x62; 32],
                    code: [0x63; 32]
                }),
            }
        );
        for (offset, value, error) in [
            (0, 0, FrameError::Invalid("magic bytes do not match")),
            (8, 7, FrameError::FutureVersion(7)),
            (8, 5, FrameError::Invalid("unsupported format version")),
            (10, 1, FrameError::Invalid("reserved field is non-zero")),
            (
                12,
                4,
                FrameError::Invalid("root slot is outside the root-slot ring"),
            ),
            (76, 0, FrameError::Invalid("magic bytes do not match")),
        ] {
            let old = core::mem::replace(&mut frame[offset], value);
            assert_eq!(Commit::decode(&frame), Err(error));
            frame[offset] = old;
        }
        frame.push(0);
        assert_eq!(
            Commit::decode(&frame),
            Err(FrameError::Invalid("trailing bytes after record"))
        );
    }

    // Fixed independent byte layout: all numeric input bytes differ in
    // order, so swapping same-width fields cannot preserve the transcript.
    #[test]
    fn current_root_authentication_transcript() {
        let sb = [0x81; 32];
        let manifest = [0x42; 32];
        let t = RootTranscript {
            format_version: 0x0201,
            record_version: 0x0403,
            algorithm_suite: 0x0605,
            policy_epoch: 0x0e0d0c0b0a090807,
            slot: 0x161514131211100f,
            transaction: 0x1e1d1c1b1a191817,
            generation: 0x262524232221201f,
            next_inode: 0x2e2d2c2b2a292827,
            inode_count: 0x363534333231302f,
            superblock_checksum: 0x3e3d3c3b3a393837,
            manifest_checksum: 0x464544434241403f,
            manifest_entries: 0x4e4d4c4b4a494847,
            superblock_digest: &sb,
            manifest_digest: &manifest,
        };
        let mut actual = Vec::new();
        t.feed(|block| actual.extend_from_slice(block));
        let mut expected =
            b"tidefs.local-filesystem.root-authentication.bound-manifest-root".to_vec();
        expected.extend(1u8..=78);
        expected.extend_from_slice(&sb);
        expected.extend_from_slice(&manifest);
        assert_eq!(actual, expected);
    }
}
