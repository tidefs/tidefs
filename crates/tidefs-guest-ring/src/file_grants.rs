// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/// Host-selected operations for an exact-root virtiofs attachment. Each applies
/// across the exported root; the names of individual files are not a boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileGrants(u8);
impl FileGrants {
    pub(crate) const READ_ONLY: Self = Self(0);
    pub const WRITE: Self = Self(1);
    pub const RESIZE: Self = Self(2);
    pub const RENAME: Self = Self(4);
    pub const LINK: Self = Self(8);
    pub const CREATE: Self = Self(32);
    pub const UNLINK: Self = Self(16);
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    pub(super) const fn permits(self, requested: Self) -> bool {
        include!("grant-contains.inc")
    }
    pub(super) fn writable_open(self) -> bool {
        self.permits(Self::WRITE) || self.permits(Self::RESIZE)
    }
    pub(super) fn writable_root(self) -> bool {
        self.permits(Self::RENAME)
            || self.permits(Self::LINK)
            || self.permits(Self::UNLINK)
            || self.permits(Self::CREATE)
    }
    /// A nonempty, comma-separated list. Reject unknown names and duplicates;
    /// never default to wider authority on malformed supervisor input.
    pub fn parse(list: &str) -> Option<Self> {
        let mut grants = Self::READ_ONLY;
        for name in list.split(',') {
            let op = match name {
                "write" => Self::WRITE,
                "resize" => Self::RESIZE,
                "rename" => Self::RENAME,
                "link" => Self::LINK,
                "create" => Self::CREATE,
                "unlink" => Self::UNLINK,
                _ => return None,
            };
            if grants.permits(op) {
                return None;
            }
            grants = grants.union(op);
        }
        Some(grants)
    }
}

#[cfg(test)]
mod tests {
    use super::FileGrants as G;
    #[test]
    fn lists_grant_only_named_operations_in_any_order() {
        let ops = [
            ("write", G::WRITE),
            ("resize", G::RESIZE),
            ("rename", G::RENAME),
            ("link", G::LINK),
            ("unlink", G::UNLINK),
            ("create", G::CREATE),
        ];
        for mask in 1..64 {
            let mut list = Vec::new();
            for (i, (name, _)) in ops.iter().enumerate() {
                if mask & (1 << i) != 0 {
                    list.push(*name);
                }
            }
            let g = G::parse(&list.join(",")).unwrap();
            list.reverse();
            assert_eq!(G::parse(&list.join(",")), Some(g));
            for (name, op) in ops {
                assert_eq!(g.permits(op), list.contains(&name));
            }
            assert_eq!(
                g.writable_open(),
                list.contains(&"write") || list.contains(&"resize")
            );
            assert_eq!(
                g.writable_root(),
                list.contains(&"rename")
                    || list.contains(&"link")
                    || list.contains(&"unlink")
                    || list.contains(&"create")
            );
        }
        for text in [
            "",
            ",",
            "all",
            "write,",
            "rename,,link",
            "write, write",
            "write,write",
            "WRITE",
            "write,mkdir",
            "unlink\0",
        ] {
            assert_eq!(G::parse(text), None);
        }
        assert!(!G::READ_ONLY.permits(G::READ_ONLY));
    }
}
