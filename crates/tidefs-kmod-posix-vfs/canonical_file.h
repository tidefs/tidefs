/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_CANONICAL_FILE_H
#define TIDEFS_CANONICAL_FILE_H

#include <linux/cred.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/filelock.h>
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

/* Only cooperating file-member owners are fenced by flock. The existing
 * native reader's inode write denial also excludes this O_RDWR open.
 * Do not give the mounting task a duplicate of the protected descriptor.
 */
static inline struct file *tidefs_claim_member_file(const char *path)
{
	struct file *probe, *file;
	struct file_lock *lock;
	struct inode *inode;
	int err;

	probe = filp_open(path, O_PATH | O_NOFOLLOW, 0);
	if (IS_ERR(probe))
		return probe;
	inode = file_inode(probe);
	if (!S_ISREG(inode->i_mode) || inode->i_sb->s_magic != EXT4_SUPER_MAGIC ||
	    !uid_eq(inode->i_uid, GLOBAL_ROOT_UID) || (inode->i_mode & 0077) ||
	    IS_SWAPFILE(inode)) {
		file = ERR_PTR(-EOPNOTSUPP);
		goto drop_probe;
	}
	err = inode_permission(mnt_idmap(probe->f_path.mnt), inode,
			       MAY_OPEN | MAY_READ | MAY_WRITE);
	if (err) {
		file = ERR_PTR(err);
		goto drop_probe;
	}
	file = dentry_open(&probe->f_path, O_RDWR | O_LARGEFILE, current_cred());
	if (IS_ERR(file))
		goto drop_probe;
	lock = locks_alloc_lock();
	if (!lock || file->f_op->flock) {
		err = lock ? -EOPNOTSUPP : -ENOMEM;
	} else {
		lock->c.flc_flags = FL_FLOCK;
		lock->c.flc_type = F_WRLCK;
		lock->c.flc_owner = file;
		lock->c.flc_file = file;
		lock->c.flc_pid = task_tgid_nr(current);
		lock->fl_end = OFFSET_MAX;
		err = locks_lock_file_wait(file, lock);
	}
	if (lock)
		locks_free_lock(lock);
	if (err) {
		fput(file);
		file = ERR_PTR(err == -EAGAIN ? -EBUSY : err);
	}
drop_probe:
	fput(probe);
	return file;
}

static inline void tidefs_unpin_member_file(struct file *file)
{
	allow_write_access(file);
	fput(file);
}
#endif
