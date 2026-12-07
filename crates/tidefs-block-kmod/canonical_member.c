/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/capability.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/magic.h>
#include <linux/module.h>
#include <linux/pagemap.h>

static char canonical_spec[164]; /* 32/32/32/64 plus NUL */
module_param_string(canonical_spec, canonical_spec, sizeof(canonical_spec), 0400);
MODULE_PARM_DESC(canonical_spec, "Exact pool/member/volume/root hex identity for canonical_member_fd");

const char *tidefs_block_canonical_spec(void);
struct file *tidefs_block_pin(unsigned int fd);
void tidefs_block_unpin(struct file *file);
u64 tidefs_block_lower_bytes(struct file *file);
struct page *tidefs_block_page(struct file *file, u64 offset);

const char *tidefs_block_canonical_spec(void)
{
	return canonical_spec;
}

struct file *tidefs_block_pin(unsigned int fd)
{
	struct file *file;
	struct inode *inode;
	int err;

	if (!capable(CAP_SYS_ADMIN))
		return ERR_PTR(-EPERM);
	file = fget(fd);
	if (!file)
		return ERR_PTR(-EBADF);
	inode = file_inode(file);
	if ((file->f_mode & (FMODE_READ | FMODE_WRITE)) != FMODE_READ ||
	    !S_ISREG(inode->i_mode) || file->f_mapping != inode->i_mapping ||
	    (inode->i_sb->s_magic != EXT4_SUPER_MAGIC &&
	     inode->i_sb->s_magic != XFS_SUPER_MAGIC &&
	     inode->i_sb->s_magic != BTRFS_SUPER_MAGIC)) {
		err = -EOPNOTSUPP;
		goto fail;
	}
	err = deny_write_access(file);
	if (!err)
		return file;
fail:
	fput(file);
	return ERR_PTR(err);
}

void tidefs_block_unpin(struct file *file)
{
	allow_write_access(file);
	fput(file);
}

u64 tidefs_block_lower_bytes(struct file *file)
{
	return i_size_read(file_inode(file));
}

struct page *tidefs_block_page(struct file *file, u64 offset)
{
	return read_cache_page(file->f_mapping, offset >> PAGE_SHIFT, NULL, file);
}
