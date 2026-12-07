/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_CANONICAL_FILE_H
#define TIDEFS_CANONICAL_FILE_H

#include <linux/cred.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/magic.h>
#include <linux/mount.h>

/* The canonical regular-file profile shares its allowed lower filesystems
 * with tidefs-local-member. Hold this lower *inode* from before the first
 * sector read until after VFS drains the view. A loop device claim or a
 * read-only open alone would not block writers through another pathname.
 */
static inline struct file *tidefs_pin_member_file(const char *path)
{
	struct file *probe, *file;
	struct inode *inode;
	int err;

	if (!path || !*path)
		return ERR_PTR(-EINVAL);
	/* O_PATH resolves a stable inode without calling an untrusted source's
	 * ->open (for example a device driver or FIFO). Do not resolve the
	 * pathname again after checking the inode and lower filesystem.
	 */
	probe = filp_open(path, O_PATH | O_NOFOLLOW, 0);
	if (IS_ERR(probe))
		return probe;
	inode = file_inode(probe);
	if (!S_ISREG(inode->i_mode) ||
	    (inode->i_sb->s_magic != EXT4_SUPER_MAGIC &&
	     inode->i_sb->s_magic != XFS_SUPER_MAGIC &&
	     inode->i_sb->s_magic != BTRFS_SUPER_MAGIC)) {
		file = ERR_PTR(-EOPNOTSUPP);
		goto out_probe;
	}
	err = inode_permission(mnt_idmap(probe->f_path.mnt), inode, MAY_OPEN | MAY_READ);
	if (err) {
		file = ERR_PTR(err);
		goto out_probe;
	}
	file = dentry_open(&probe->f_path, O_RDONLY | O_LARGEFILE, current_cred());
out_probe:
	fput(probe);
	if (IS_ERR(file))
		return file;
	err = deny_write_access(file);
	if (err) {
		fput(file);
		return ERR_PTR(err);
	}
	return file;
}

static inline void tidefs_unpin_member_file(struct file *file)
{
	allow_write_access(file);
	fput(file);
}
#endif
