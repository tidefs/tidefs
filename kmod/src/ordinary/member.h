/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_ORDINARY_MEMBER_H
#define TIDEFS_ORDINARY_MEMBER_H

/* Build this glue once per carrier. Linux uses the holder address to
 * arbitrate custody; the same block device cannot be held by two modules.
 */
#include <linux/blkdev.h>
#include <linux/capability.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/mutex.h>

struct file *tidefs_claim_ordinary_member(u32 fd, u64 *bytes, bool write);
struct file *tidefs_claim_ordinary_file(struct file *input, u64 *bytes, bool write);
void tidefs_release_ordinary_member(struct file *member);
ssize_t tidefs_read_ordinary_member(struct file *member, u64 at, void *out, size_t len);

ssize_t tidefs_write_ordinary_member(struct file *member, u64 at, const void *buf, size_t len);
int tidefs_sync_ordinary_member(struct file *member);

/* Linux permits multiple claims with the same holder address. Serialize
 * acquisitions from this carrier and reject a nested claim for that disk. */
static DEFINE_MUTEX(tidefs_ordinary_claim_mutex);
static char tidefs_ordinary_holder;

struct file *tidefs_claim_ordinary_file(struct file *input, u64 *bytes, bool write)
{
	struct block_device *expected, *held;
	struct file *member;
	unsigned long partition = 1;
	int err;

	if (!capable(CAP_SYS_ADMIN))
		return ERR_PTR(-EPERM);
	if (!S_ISBLK(file_inode(input)->i_mode) ||
	    (input->f_mode & (FMODE_READ | FMODE_WRITE)) != FMODE_READ)
		return ERR_PTR(-EOPNOTSUPP);
	expected = file_bdev(input);
	if (bdev_is_partition(expected) || (expected->bd_disk->flags & GENHD_FL_REMOVABLE))
		return ERR_PTR(-EOPNOTSUPP);

	/* Keep the original open through the exclusive claim, and compare the
	 * actual bdev objects. No reopen by path or authority from a dev_t alone.
	 */
	mutex_lock(&tidefs_ordinary_claim_mutex);
	member = bdev_file_open_by_dev(expected->bd_dev,
			BLK_OPEN_READ | BLK_OPEN_RESTRICT_WRITES | (write ? BLK_OPEN_WRITE : 0),
			&tidefs_ordinary_holder, NULL);
	if (IS_ERR(member))
		goto out_claim;
	err = -EOPNOTSUPP;
	held = file_bdev(member);
	if (held != expected) {
		err = -ESTALE;
		goto fail_member;
	}
	if (write && ((member->f_mode & (FMODE_READ | FMODE_WRITE)) !=
		      (FMODE_READ | FMODE_WRITE) || bdev_read_only(held))) {
		err = -EROFS;
		goto fail_member;
	}
	/* Linux can globally disable write-open exclusion, even though the
	 * claim above succeeds. Test the actual writer accounting under its
	 * lock. Also reject partition aliases, whose writer counts are separate.
	 * The administrator must not change the partition table, backing stack
	 * or media through any other privileged control plane while held.
	 */
	mutex_lock(&held->bd_disk->open_mutex);
	if (held->bd_writers >= 0 || held->bd_holder != &tidefs_ordinary_holder) {
		pr_err("ordinary member: Linux did not exclude write opens\n");
		mutex_unlock(&held->bd_disk->open_mutex);
		goto fail_member;
	}
	/* Linux counts both the bdev and its whole disk, identical here. */
	if (held->bd_holders != 2) {
		err = -EBUSY;
		mutex_unlock(&held->bd_disk->open_mutex);
		goto fail_member;
	}
	if (xa_find(&held->bd_disk->part_tbl, &partition, ULONG_MAX, XA_PRESENT)) {
		mutex_unlock(&held->bd_disk->open_mutex);
		goto fail_member;
	}
	*bytes = bdev_nr_bytes(held);
	mutex_unlock(&held->bd_disk->open_mutex);
	goto out_claim;

fail_member:
	__fput_sync(member);
	member = ERR_PTR(err);
out_claim:
	mutex_unlock(&tidefs_ordinary_claim_mutex);
	return member;
}

struct file *tidefs_claim_ordinary_member(u32 fd, u64 *bytes, bool write)
{
	struct file *input, *member;

	if (!capable(CAP_SYS_ADMIN))
		return ERR_PTR(-EPERM);
	input = fget(fd);
	if (!input)
		return ERR_PTR(-EBADF);
	member = tidefs_claim_ordinary_file(input, bytes, write);
	fput(input);
	return member;
}

void tidefs_release_ordinary_member(struct file *member)
{
	/* The queue must already be stopped before releasing the lower claim. */
	__fput_sync(member);
}

ssize_t tidefs_read_ordinary_member(struct file *member, u64 at, void *out, size_t len)
{
	loff_t pos = at;

	if (len > MAX_RW_COUNT || at > S64_MAX - len)
		return -EINVAL;
	return kernel_read(member, out, len, &pos);
}

ssize_t tidefs_write_ordinary_member(struct file *member, u64 at, const void *buf, size_t len)
{
	loff_t pos = at;

	if (!(member->f_mode & FMODE_WRITE))
		return -EROFS;
	if (len > MAX_RW_COUNT || at > S64_MAX - len)
		return -EINVAL;
	return kernel_write(member, buf, len, &pos);
}

int tidefs_sync_ordinary_member(struct file *member)
{
	if (!(member->f_mode & FMODE_WRITE))
		return -EROFS;
	return vfs_fsync(member, 1);
}

#endif
