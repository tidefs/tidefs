/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/blkdev.h>
#include <linux/capability.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/module.h>

/* Pool (63) + slash + dataset path (4096) + NUL. */
static char ordinary_target[63 + 1 + 4096 + 1];
module_param_string(ordinary_target, ordinary_target, sizeof(ordinary_target), 0400);
MODULE_PARM_DESC(ordinary_target, "Exact ordinary Pool catalog volume path");

const char *tidefs_block_ordinary_target(void);

const char *tidefs_block_ordinary_target(void)
{
	return ordinary_target;
}

struct file *tidefs_claim_ordinary_member(u32 fd, u64 *bytes, bool write);
void tidefs_release_ordinary_member(struct file *member);
ssize_t tidefs_read_ordinary_member(struct file *member, u64 at, void *out, size_t len);
ssize_t tidefs_write_ordinary_member(struct file *member, u64 at, const void *buf, size_t len);
int tidefs_sync_ordinary_member(struct file *member);

static bool ordinary_write;
module_param(ordinary_write, bool, 0400);
MODULE_PARM_DESC(ordinary_write, "Require the bounded writable singleton Pool member");
bool tidefs_block_ordinary_write(void);

bool tidefs_block_ordinary_write(void)
{
	return ordinary_write;
}

static char tidefs_ordinary_holder;

struct file *tidefs_claim_ordinary_member(u32 fd, u64 *bytes, bool write)
{
	struct block_device *expected, *held;
	struct file *input, *member;
	unsigned long partition = 1;
	int err;

	if (!capable(CAP_SYS_ADMIN))
		return ERR_PTR(-EPERM);
	input = fget(fd);
	if (!input)
		return ERR_PTR(-EBADF);
	err = -EOPNOTSUPP;
	if (!S_ISBLK(file_inode(input)->i_mode) ||
	    (input->f_mode & (FMODE_READ | FMODE_WRITE)) != FMODE_READ)
		goto fail_input;
	expected = file_bdev(input);
	if (bdev_is_partition(expected) || (expected->bd_disk->flags & GENHD_FL_REMOVABLE))
		goto fail_input;

	/* Keep the original open through the exclusive claim, and compare the
	 * actual bdev objects. No reopen by path or authority from a dev_t alone.
	 */
	member = bdev_file_open_by_dev(expected->bd_dev,
			BLK_OPEN_READ | BLK_OPEN_RESTRICT_WRITES | (write ? BLK_OPEN_WRITE : 0),
			&tidefs_ordinary_holder, NULL);
	if (IS_ERR(member)) {
		err = PTR_ERR(member);
		goto fail_input;
	}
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
	if (xa_find(&held->bd_disk->part_tbl, &partition, ULONG_MAX, XA_PRESENT)) {
		mutex_unlock(&held->bd_disk->open_mutex);
		goto fail_member;
	}
	*bytes = bdev_nr_bytes(held);
	mutex_unlock(&held->bd_disk->open_mutex);
	fput(input);
	return member;

fail_member:
	__fput_sync(member);
fail_input:
	fput(input);
	return ERR_PTR(err);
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
