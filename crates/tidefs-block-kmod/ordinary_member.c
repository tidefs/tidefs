/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/module.h>

#include "../../kmod/src/ordinary/member.h"

/* Pool (63) + slash + dataset path (4096) + NUL. */
static char ordinary_target[63 + 1 + 4096 + 1];
module_param_string(ordinary_target, ordinary_target, sizeof(ordinary_target), 0400);
MODULE_PARM_DESC(ordinary_target, "Exact ordinary Pool catalog volume path");

const char *tidefs_block_ordinary_target(void);

const char *tidefs_block_ordinary_target(void)
{
	return ordinary_target;
}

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
