// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
//! Voter enrollment is selected by the same root as the filesystem. The
//! ordinary catalog reader never treats this lifecycle record as a local mount.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FilesystemBinding {
    pub dataset: DatasetId,
    pub slot: u64,
    pub seed: [u8; 32],
    pub journal: [u8; 32],
}

impl FilesystemBinding {
    fn validate(self) -> Result<(), Error> {
        if !(1..=3).contains(&self.slot) || self.seed == [0; 32] || self.journal == [0; 32] {
            return Err(Error::FilesystemBindingMismatch);
        }
        Ok(())
    }

    fn encode(self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let mut row = [0; 88];
        row[..16].copy_from_slice(&self.dataset.0);
        row[16..24].copy_from_slice(&self.slot.to_le_bytes());
        row[24..56].copy_from_slice(&self.seed);
        row[56..].copy_from_slice(&self.journal);
        Tree::FilesystemBinding.encode(&row)
    }
}

pub(super) fn read(bytes: &[u8]) -> Result<Option<FilesystemBinding>, Error> {
    if bytes.get(10..12) != Some(&(Tree::FilesystemBinding as u16).to_le_bytes()) {
        return Ok(None);
    }
    let mut rows = Tree::FilesystemBinding.rows(bytes)?;
    let row = rows.next().ok_or(Error::InvalidLeaf)?;
    if rows.next().is_some() {
        return Err(Error::InvalidLeaf);
    }
    let binding = FilesystemBinding {
        dataset: DatasetId(row[..16].try_into().unwrap()),
        slot: u64_at(row, 16),
        seed: row[24..56].try_into().unwrap(),
        journal: row[56..].try_into().unwrap(),
    };
    binding.validate()?;
    Ok(Some(binding))
}

pub(super) fn verify_root(
    member: &MemberReader,
    root: RecoveredRoot,
    catalog: &Catalog,
    retired: &Retirements,
    prior: Option<&PoolView<'_>>,
    binding: FilesystemBinding,
) -> Result<(), Error> {
    if member.format() != crate::MemberFormat::AppendOnly
        || !retired.is_empty()
        || catalog.len() != 1
        || !matches!(
            catalog.get(&binding.dataset.0),
            Some(Dataset::Filesystem(_))
        )
        || prior.is_some_and(|v| {
            !v.snapshots.is_empty()
                || v.root.roots.catalog != root.roots.catalog
                || v.filesystem_binding.is_some_and(|old| {
                    old != binding || v.root.roots.lifecycle != root.roots.lifecycle
                })
        })
    {
        return Err(Error::FilesystemBindingMismatch);
    }
    Ok(())
}

impl MemberReader {
    /// A binding check does not grant writable access. Require the exact
    /// locked journal identity supplied by its caller and a fully mirrored tip.
    pub fn verify_filesystem_binding(
        &self,
        expected: FilesystemBinding,
    ) -> Result<RootStamp, Error> {
        let (_, view, _) = self.inspect_catalog(0.into(), CatalogUse::VerifyFilesystemBinding)?;
        if view.filesystem_binding != Some(expected)
            || view.missing_root_copies() != Some(0)
            || view.filesystem_logical_root(expected.dataset)? != expected.seed
        {
            return Err(Error::FilesystemBindingMismatch);
        }
        Ok(view.stamp())
    }
}

impl LocalPool {
    /// Verify the seed and acquire exclusive custody before creating the
    /// journal. The callback must return its durable, locked identity.
    pub fn bind_filesystem<T>(
        path: &Path,
        member: MemberIdentity,
        dataset: DatasetId,
        slot: u64,
        seed: [u8; 32],
        create_journal: impl FnOnce() -> std::io::Result<(T, [u8; 32])>,
    ) -> Result<(RootStamp, T), Error> {
        if !(1..=3).contains(&slot) || seed == [0; 32] {
            return Err(Error::FilesystemBindingMismatch);
        }
        let (pending, ()) = PendingTakeover::inspect(path, member, 0.into(), |v| {
            if v.verified_filesystem_seed(dataset)? != seed {
                return Err(Error::FilesystemBindingMismatch);
            }
            Ok(())
        })?;
        let (mut owner, (journal, identity)) = pending.finish(
            2,
            || create_journal().map_err(Error::from),
            JoinedMember::new,
            JoinedMember::publish_root,
        )?;
        let binding = FilesystemBinding {
            dataset,
            slot,
            seed,
            journal: identity,
        };
        let generation = owner.revision()?;
        owner.reserve(2)?;
        let catalog = owner.member.head.ok_or(Error::NoPublishedRoot)?.1.catalog;
        let leaf = binding.encode()?;
        let lifecycle = owner
            .member
            .persist_frame(PoolTree::Lifecycle.key(member.pool, generation), &leaf)?;
        let published = owner.publish_trees(catalog, lifecycle, generation)?;
        let selected = owner.member.reader().verify_filesystem_binding(binding)?;
        published.confirm_exact(selected)?;
        Ok((selected, journal))
    }
}
