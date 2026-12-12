// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! One inline record or the authenticated root of the same counted tree used
//! by the mounted namespace. The filesystem manifest protects every page.
use std::collections::BTreeSet;
use std::sync::Arc;

use tidefs_local_object_store::{checksum64, IntegrityDigest64, ObjectKey};
use tidefs_types_vfs_core::{Generation, InodeId, NodeKind};

use super::{
    row_bytes, DirectoryTable, Leaf, Node, PageSeal, View, INLINE_MAX, INLINE_RETURN, LEAF_MAX,
};
use crate::constants::FILESYSTEM_FORMAT_VERSION;
use crate::encoding::{push_u16, push_u32, push_u64, Decoder};
use crate::error::FileSystemError;
use crate::helpers::{kind_bits, validate_name};
use crate::object_keys::FilesystemObjectKeyspace;
use crate::types::{
    InodeRecord, NamespaceEntry, TransactionManifestEntry, TransactionManifestObjectRole,
    DIRECTORY_MAGIC,
};
use crate::Result;

use crate::root_authentication_wire::{DIRECTORY_INDEXED as INDEXED, DIRECTORY_INLINE as INLINE};
const PAGE_MAGIC: [u8; 8] = *b"VFSDPAGE";
const PAGE_DOMAIN: &[u8] = b"tidefs:filesystem:directory-page";
const PAGE_MAX: usize = 4096;
// Every admitted branch is balanced and nonempty. This also caps malicious
// recursion before untrusted child sizes or height can influence allocation.
const MAX_HEIGHT: u8 = 64;

fn corrupt(reason: &'static str) -> FileSystemError {
    FileSystemError::CorruptState { reason }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PageBinding {
    key: ObjectKey,
    checksum: IntegrityDigest64,
    birth: u64,
    inode: InodeId,
    keyspace: FilesystemObjectKeyspace,
    children: Option<(ObjectKey, ObjectKey)>,
}

impl PageBinding {
    fn entry(self) -> TransactionManifestEntry {
        TransactionManifestEntry {
            role: TransactionManifestObjectRole::DirectoryPage,
            object_key: self.key,
            checksum: self.checksum,
        }
    }
}

fn page_key(keyspace: FilesystemObjectKeyspace, bytes: &[u8]) -> ObjectKey {
    let mut hash = blake3::Hasher::new();
    hash.update(PAGE_DOMAIN);
    hash.update(bytes);
    keyspace.scope(ObjectKey::from_bytes32(*hash.finalize().as_bytes()))
}

fn push_name(out: &mut Vec<u8>, name: &[u8]) {
    push_u32(out, name.len() as u32);
    out.extend_from_slice(name);
}

fn read_name(decoder: &mut Decoder<'_>) -> Result<Vec<u8>> {
    let len = decoder.read_name_len()?;
    let name = decoder.read_bytes(len)?.to_vec();
    validate_name(&name)?;
    Ok(name)
}

fn push_rows(out: &mut Vec<u8>, rows: &[Arc<NamespaceEntry>]) {
    for row in rows {
        push_name(out, &row.name);
        push_u64(out, row.inode_id.get());
        push_u64(out, row.generation.get());
        push_u32(out, row.kind().as_u32());
    }
}

fn read_rows(decoder: &mut Decoder<'_>, count: usize, limit: usize) -> Result<Leaf> {
    if count > limit / 25 {
        return Err(corrupt("directory row count exceeds page budget"));
    }
    let mut leaf = Leaf::default();
    for _ in 0..count {
        let name = read_name(decoder)?;
        let inode_id = InodeId::new(decoder.read_u64()?);
        let generation = Generation::new(decoder.read_u64()?);
        let kind = NodeKind::try_from(decoder.read_u32()?)
            .map_err(|_| corrupt("unknown directory entry kind"))?;
        if leaf.rows.last().is_some_and(|row| row.name >= name) {
            return Err(corrupt("directory page names are not strictly ordered"));
        }
        let entry = NamespaceEntry {
            name,
            inode_id,
            generation,
            facets: kind.to_facets(),
            mode: kind_bits(kind),
        };
        leaf.bytes += row_bytes(&entry);
        if leaf.bytes > limit {
            return Err(corrupt("directory entries exceed page byte limit"));
        }
        leaf.rows.push(Arc::new(entry));
    }
    Ok(leaf)
}

fn read_key(decoder: &mut Decoder<'_>) -> Result<ObjectKey> {
    let mut key = [0; 32];
    key.copy_from_slice(decoder.read_bytes(32)?);
    Ok(ObjectKey::from_bytes32(key))
}

#[derive(Clone, Copy)]
struct Header {
    inode: InodeId,
    version: u64,
    count: usize,
}

enum Root {
    Inline(Header, Leaf),
    Indexed(Header, ObjectKey),
}

fn read_root(bytes: &[u8]) -> Result<Root> {
    let mut decoder = Decoder::new("filesystem directory root", bytes);
    decoder.expect_magic(DIRECTORY_MAGIC)?;
    if decoder.read_u16()? != FILESYSTEM_FORMAT_VERSION {
        return Err(corrupt("unsupported directory root format"));
    }
    let layout = decoder.read_u16()?;
    let inode = InodeId::new(decoder.read_u64()?);
    let header = Header {
        inode,
        version: decoder.read_u64()?,
        count: decoder.read_count()?,
    };
    let root = match layout {
        INLINE => Root::Inline(header, read_rows(&mut decoder, header.count, INLINE_MAX)?),
        INDEXED if header.count > 0 => Root::Indexed(header, read_key(&mut decoder)?),
        _ => return Err(corrupt("invalid directory root layout")),
    };
    decoder.finish()?;
    Ok(root)
}

#[cfg(feature = "replication-io")]
pub(crate) fn validate_root_record(bytes: &[u8]) -> Result<()> {
    read_root(bytes).map(drop)
}

pub(crate) fn directory_inode(bytes: &[u8]) -> Result<InodeId> {
    match read_root(bytes)? {
        Root::Inline(h, _) | Root::Indexed(h, _) => Ok(h.inode),
    }
}

struct PageHeader {
    inode: InodeId,
    birth: u64,
    height: u8,
    count: usize,
}

enum Page {
    Leaf(Leaf),
    Branch(Vec<u8>, ObjectKey, ObjectKey),
}

fn read_page(bytes: &[u8]) -> Result<(PageHeader, Page)> {
    if bytes.len() > PAGE_MAX {
        return Err(corrupt("directory page exceeds encoded page limit"));
    }
    let mut decoder = Decoder::new("filesystem directory page", bytes);
    decoder.expect_magic(PAGE_MAGIC)?;
    let inode = InodeId::new(decoder.read_u64()?);
    let birth = decoder.read_u64()?;
    let height = decoder.read_u8()?;
    let count = decoder.read_count()?;
    if inode.get() == 0 || birth == 0 || count == 0 || height == 0 || height > MAX_HEIGHT {
        return Err(corrupt(
            "invalid directory page owner, birth, rank or height",
        ));
    }
    let page = if height == 1 {
        Page::Leaf(read_rows(&mut decoder, count, LEAF_MAX)?)
    } else {
        let pivot = read_name(&mut decoder)?;
        let left = read_key(&mut decoder)?;
        let right = read_key(&mut decoder)?;
        if left == right {
            return Err(corrupt("directory branch repeats a child"));
        }
        Page::Branch(pivot, left, right)
    };
    decoder.finish()?;
    Ok((
        PageHeader {
            inode,
            birth,
            height,
            count,
        },
        page,
    ))
}

#[cfg(feature = "replication-io")]
pub(crate) fn validate_page_record(bytes: &[u8]) -> Result<()> {
    read_page(bytes).map(drop)
}

impl Node {
    fn seal(&self) -> &PageSeal {
        match self {
            Self::Leaf(leaf) => &leaf.seal,
            Self::Branch(branch) => &branch.seal,
        }
    }

    fn last(&self) -> &[u8] {
        match self {
            Self::Leaf(leaf) => &leaf.rows.last().expect("nonempty page").name,
            Self::Branch(b) => b.right.last(),
        }
    }
}

struct PageReader<'a, F> {
    read: &'a mut F,
    inode: InodeId,
    seen: BTreeSet<ObjectKey>,
    keyspace: FilesystemObjectKeyspace,
    entries: Vec<TransactionManifestEntry>,
}

impl<B: AsRef<[u8]>, F: FnMut(ObjectKey) -> Result<B>> PageReader<'_, F> {
    fn load(&mut self, key: ObjectKey, max_height: u8, max_birth: u64) -> Result<Arc<Node>> {
        if !self.seen.insert(key) {
            return Err(corrupt("directory index references a page twice"));
        }
        let bytes = (self.read)(key)?;
        let bytes = bytes.as_ref();
        if key != page_key(self.keyspace, bytes) {
            return Err(corrupt(
                "directory page does not match scoped immutable key",
            ));
        }
        let (header, page) = read_page(bytes)?;
        if header.inode != self.inode || header.birth > max_birth || header.height > max_height {
            return Err(corrupt(
                "directory page does not match its parent scope or height",
            ));
        }
        let (node, children) = match page {
            Page::Leaf(leaf) => (Arc::new(Node::Leaf(leaf)), None),
            Page::Branch(pivot, left_key, right_key) => {
                let left = self.load(left_key, header.height - 1, header.birth)?;
                let right = self.load(right_key, header.height - 1, header.birth)?;
                if left.height().abs_diff(right.height()) > 1
                    || left.last() >= right.first()
                    || pivot != right.first()
                {
                    return Err(corrupt(
                        "directory branch does not match balanced child ranges",
                    ));
                }
                // Bound checked child counts and aggregate encoded bytes before
                // constructing the resident branch from untrusted input.
                if left.count().checked_add(right.count()) != Some(header.count)
                    || left.bytes().checked_add(right.bytes()).is_none()
                {
                    return Err(corrupt("directory branch rank or byte count is invalid"));
                }
                (Node::branch(left, right), Some((left_key, right_key)))
            }
        };
        if node.count() != header.count || node.height() != header.height {
            return Err(corrupt(
                "directory page rank or height does not match its children",
            ));
        }
        let seal = PageBinding {
            key,
            checksum: checksum64(bytes),
            birth: header.birth,
            inode: self.inode,
            keyspace: self.keyspace,
            children,
        };
        *node.seal().0.lock().unwrap() = Some(seal);
        self.entries.push(seal.entry());
        Ok(node)
    }
}

pub(crate) fn load_directory<B: AsRef<[u8]>>(
    inode: &InodeRecord,
    bytes: &[u8],
    transaction: u64,
    keyspace: FilesystemObjectKeyspace,
    mut read: impl FnMut(ObjectKey) -> Result<B>,
) -> Result<(DirectoryTable, Vec<TransactionManifestEntry>)> {
    let mut reader = PageReader {
        read: &mut read,
        inode: inode.inode_id,
        seen: BTreeSet::new(),
        keyspace,
        entries: Vec::new(),
    };
    let (header, view) = match read_root(bytes)? {
        Root::Inline(header, leaf) => (header, View::Inline(leaf)),
        Root::Indexed(header, key) => {
            let root = reader.load(key, MAX_HEIGHT, transaction)?;
            if root.bytes() <= INLINE_RETURN {
                return Err(corrupt("indexed directory should have demoted to inline"));
            }
            (header, View::Indexed(root))
        }
    };
    let directory = DirectoryTable { view };
    if header.inode != inode.inode_id
        || header.version != inode.metadata_version
        || header.count != directory.len()
    {
        return Err(corrupt(
            "directory root does not match its owning inode or rank",
        ));
    }
    Ok((directory, reader.entries))
}

struct PageWriter<'a, F, S> {
    known: &'a F,
    write: &'a mut S,
    inode: InodeId,
    transaction: u64,
    keyspace: FilesystemObjectKeyspace,
    preserve: bool,
    entries: Vec<TransactionManifestEntry>,
}

impl<F, S> PageWriter<'_, F, S>
where
    F: Fn(&TransactionManifestEntry) -> bool,
    S: FnMut(ObjectKey, &[u8]) -> Result<()>,
{
    fn stage(&mut self, node: &Node) -> Result<ObjectKey> {
        let children = match node {
            Node::Leaf(_) => None,
            Node::Branch(branch) => Some((self.stage(&branch.left)?, self.stage(&branch.right)?)),
        };
        let memo = *node.seal().0.lock().unwrap();
        let memo = memo.filter(|seal| {
            seal.inode == self.inode
                && seal.keyspace == self.keyspace
                && seal.birth <= self.transaction
        });
        if let Some(seal) = memo {
            // A branch memo is reusable only when its child keys are also
            // reused. If either child was freshly issued, encode the parent.
            if (self.known)(&seal.entry()) && seal.children == children {
                self.entries.push(seal.entry());
                return Ok(seal.key);
            }
        }
        let birth = if self.preserve {
            memo.ok_or_else(|| {
                corrupt("received directory page is missing its exact source identity")
            })?
            .birth
        } else {
            self.transaction
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&PAGE_MAGIC);
        push_u64(&mut bytes, self.inode.get());
        push_u64(&mut bytes, birth);
        bytes.push(node.height());
        push_u64(&mut bytes, node.count() as u64);
        match node {
            Node::Leaf(leaf) => push_rows(&mut bytes, &leaf.rows),
            Node::Branch(branch) => {
                let (left, right) = children.expect("branch has staged children");
                push_name(&mut bytes, &branch.pivot);
                bytes.extend_from_slice(&left.as_bytes32());
                bytes.extend_from_slice(&right.as_bytes32());
            }
        }
        if bytes.len() > PAGE_MAX {
            return Err(corrupt("staged directory page exceeds page limit"));
        }
        let seal = PageBinding {
            key: page_key(self.keyspace, &bytes),
            checksum: checksum64(&bytes),
            birth,
            inode: self.inode,
            keyspace: self.keyspace,
            children,
        };
        if self.preserve
            && memo.is_none_or(|old| old.key != seal.key || old.checksum != seal.checksum)
        {
            return Err(corrupt("received directory page changed while staging"));
        }
        (self.write)(seal.key, &bytes)?;
        *node.seal().0.lock().unwrap() = Some(seal);
        self.entries.push(seal.entry());
        Ok(seal.key)
    }
}

impl DirectoryTable {
    pub(crate) fn stage_record(
        &self,
        inode: &InodeRecord,
        transaction: u64,
        keyspace: FilesystemObjectKeyspace,
        preserve: bool,
        known: impl Fn(&TransactionManifestEntry) -> bool,
        mut write: impl FnMut(ObjectKey, &[u8]) -> Result<()>,
    ) -> Result<(Vec<u8>, Vec<TransactionManifestEntry>)> {
        let mut out = Vec::new();
        out.extend_from_slice(&DIRECTORY_MAGIC);
        push_u16(&mut out, FILESYSTEM_FORMAT_VERSION);
        push_u16(
            &mut out,
            match self.view {
                View::Inline(_) => INLINE,
                View::Indexed(_) => INDEXED,
            },
        );
        push_u64(&mut out, inode.inode_id.get());
        push_u64(&mut out, inode.metadata_version);
        push_u64(&mut out, self.len() as u64);
        let pages = match &self.view {
            View::Inline(leaf) => {
                push_rows(&mut out, &leaf.rows);
                Vec::new()
            }
            View::Indexed(root) => {
                let mut writer = PageWriter {
                    known: &known,
                    write: &mut write,
                    inode: inode.inode_id,
                    transaction,
                    keyspace,
                    preserve,
                    entries: Vec::new(),
                };
                out.extend_from_slice(&writer.stage(root)?.as_bytes32());
                writer.entries
            }
        };
        Ok((out, pages))
    }
}
