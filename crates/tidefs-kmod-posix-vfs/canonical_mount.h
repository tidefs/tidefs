// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Private, read-only canonical superblocks. No legacy global engine context. */
#include "canonical_file.h"

#define TC_NAMES 14 /* floor((4032 - 24) / 272) */
struct tc_file {
	u64 ino, offset, version;
	u32 size, links;
	u8 digest[32];
};
struct tc_name {
	u64 ino;
	u8 len, bytes[255];
};
struct tc_mount {
	struct file *member;
	u64 capacity;
	u8 dataset[16];
	unsigned int names, files;
	struct tc_file file[TC_NAMES];
	struct tc_name name[TC_NAMES];
};
int tidefs_canon_sector(void *ctx, u64 offset, u8 *sector);
int tidefs_canon_name(void *ctx, const u8 *name, size_t len, u64 ino);
int tidefs_canon_bind(void *ctx, u64 ino, u64 offset, u64 version, u32 size, const u8 *digest);
extern int tidefs_canon_import(void *ctx, u64 capacity, const u8 *arg, size_t len, u8 *dataset);
extern int tidefs_canon_verify(const u8 *sector, const u8 *dataset, u64 ino, u64 version, u32 size, const u8 *digest);

int tidefs_canon_sector(void *ctx, u64 offset, u8 *sector)
{
	struct tc_mount *m = ctx;
	loff_t pos;

	if (m->capacity < 4096 || offset > m->capacity - 4096 || (offset & 4095))
		return -EIO;
	pos = offset;
	return kernel_read(m->member, sector, 4096, &pos) == 4096 ? 0 : -EIO;
}
int tidefs_canon_name(void *ctx, const u8 *name, size_t len, u64 ino)
{
	struct tc_mount *m = ctx;
	struct tc_name *n;

	/* Inode 1 is the synthetic root. Refuse an unrepresentable Linux ino. */
	if (ino <= 1 || ino > ULONG_MAX || !len || len > 255 || m->names >= TC_NAMES)
		return -EOVERFLOW;
	n = &m->name[m->names++];
	n->ino = ino;
	n->len = len;
	memcpy(n->bytes, name, len);
	return 0;
}
int tidefs_canon_bind(void *ctx, u64 ino, u64 offset, u64 version, u32 size, const u8 *digest)
{
	struct tc_mount *m = ctx;
	struct tc_file *f;
	unsigned int i;

	if (m->files >= TC_NAMES || size > 4032)
		return -EOVERFLOW;
	f = &m->file[m->files++];
	f->ino = ino;
	f->offset = offset;
	f->version = version;
	f->size = size;
	memcpy(f->digest, digest, 32);
	for (i = 0; i < m->names; i++)
		if (m->name[i].ino == ino)
			f->links++;
	return f->links ? 0 : -EIO;
}
static ssize_t tc_read(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct tc_mount *m = inode->i_sb->s_fs_info;
	struct tc_file *f = inode->i_private;
	u8 *sector;
	ssize_t ret;
	size_t n;

	if (iocb->ki_pos < 0)
		return -EINVAL;
	if ((u64)iocb->ki_pos >= f->size || !iov_iter_count(to))
		return 0;
	sector = kmalloc(4096, GFP_NOFS);
	if (!sector)
		return -ENOMEM;
	ret = tidefs_canon_sector(m, f->offset, sector);
	if (!ret)
		ret = tidefs_canon_verify(sector, m->dataset, f->ino,
					f->version, f->size, f->digest);
	if (!ret) {
		n = min_t(size_t, f->size - iocb->ki_pos, iov_iter_count(to));
		ret = copy_to_iter(sector + 64 + iocb->ki_pos, n, to);
		if (ret)
			iocb->ki_pos += ret;
		else
			ret = -EFAULT;
	}
	kfree(sector);
	return ret;
}
static const struct file_operations tc_fops = {
	.owner = THIS_MODULE,
	.read_iter = tc_read,
	.llseek = generic_file_llseek,
};
static struct dentry *tc_lookup(struct inode *parent, struct dentry *dentry, unsigned int flags)
{
	struct tc_mount *m = parent->i_sb->s_fs_info;
	unsigned int i, j;

	for (i = 0; i < m->names; i++) {
		struct tc_name *n = &m->name[i];
		if (dentry->d_name.len != n->len ||
		    memcmp(dentry->d_name.name, n->bytes, n->len))
			continue;
		for (j = 0; j < m->files; j++) {
			struct tc_file *f = &m->file[j];
			struct inode *inode;
			if (n->ino != f->ino)
				continue;
			inode = iget_locked(parent->i_sb, f->ino);
			if (!inode)
				return ERR_PTR(-ENOMEM);
			if (inode_state_read_once(inode) & I_NEW) {
				inode->i_mode = S_IFREG | 0400;
				inode->i_uid = parent->i_uid;
				inode->i_gid = parent->i_gid;
				inode->i_private = f;
				inode->i_fop = &tc_fops;
				i_size_write(inode, f->size);
				set_nlink(inode, f->links);
				unlock_new_inode(inode);
			}
			return d_splice_alias(inode, dentry);
		}
		return ERR_PTR(-EIO);
	}
	d_add(dentry, NULL);
	return NULL;
}
static int tc_iterate(struct file *file, struct dir_context *ctx)
{
	struct tc_mount *m = file_inode(file)->i_sb->s_fs_info;

	if (ctx->pos < 0)
		return -EINVAL;
	if (!dir_emit_dots(file, ctx))
		return 0;
	while (ctx->pos < (loff_t)m->names + 2) {
		struct tc_name *n = &m->name[ctx->pos - 2];

		if (!dir_emit(ctx, n->bytes, n->len, n->ino, DT_REG))
			break;
		ctx->pos++;
	}
	return 0;
}
static const struct inode_operations tc_dir_iops = {
	.lookup = tc_lookup,
};
static const struct file_operations tc_dir_fops = {
	.owner = THIS_MODULE,
	.iterate_shared = tc_iterate,
	.llseek = generic_file_llseek,
};
static const struct super_operations tidefs_canon_sops = {
	.statfs = simple_statfs,
};
static int tidefs_canon_fill(struct super_block *sb, struct fs_context *fc)
{
	struct tidefs_posix_vfs_fs_context *args = fc->fs_private;
	struct tc_mount *m;
	struct inode *root;
	int err;
	sb->s_op = &tidefs_canon_sops;
	m = kzalloc(sizeof(*m), GFP_KERNEL);
	if (!m)
		return -ENOMEM;
	sb->s_fs_info = m;
	m->member = tidefs_pin_member_file(fc->source);
	if (IS_ERR(m->member)) {
		err = PTR_ERR(m->member);
		m->member = NULL;
		return err;
	}
	m->capacity = i_size_read(file_inode(m->member));
	err = tidefs_canon_import(m, m->capacity,
				 args->canonical, strlen(args->canonical), m->dataset);
	if (err)
		return err;
	sb->s_flags |= SB_RDONLY | SB_NOATIME;
	sb->s_magic = 0x54494445;
	sb->s_blocksize = 4096;
	sb->s_blocksize_bits = 12;
	sb->s_maxbytes = 4032;
	root = new_inode(sb);
	if (!root)
		return -ENOMEM;
	root->i_ino = 1;
	inode_init_owner(&nop_mnt_idmap, root, NULL, S_IFDIR | 0500);
	set_nlink(root, 2);
	root->i_op = &tc_dir_iops;
	root->i_fop = &tc_dir_fops;
	sb->s_root = d_make_root(root);
	return sb->s_root ? 0 : -ENOMEM;
}
static void tidefs_canon_kill(struct super_block *sb)
{
	struct tc_mount *m = sb->s_fs_info;
	kill_anon_super(sb);
	if (m && m->member)
		tidefs_unpin_member_file(m->member);
	kfree(m);
}
