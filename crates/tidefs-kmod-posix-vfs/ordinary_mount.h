/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Linux projection of an immutable checked ordinary Pool namespace. */
struct tidefs_ordinary_attr {
	u32 mode, uid, gid, links;
	u64 size, blocks;
	s64 times[4];
};

int tidefs_ordinary_open(struct file *input, const char *name, size_t len,
			 const u8 *key, void **out);
void tidefs_ordinary_close(void *mount);
int tidefs_ordinary_attr(const void *mount, u64 ino, struct tidefs_ordinary_attr *out);
int tidefs_ordinary_lookup(const void *mount, u64 parent, const u8 *name, size_t len, u64 *out);
int tidefs_ordinary_dirent(const void *mount, u64 parent, size_t index, u64 *ino,
			   u32 *kind, const u8 **name);
ssize_t tidefs_ordinary_segment(const void *mount, u64 ino, u64 at, size_t len,
				const u8 **bytes);

static const struct inode_operations ordinary_dir_iops;
static const struct inode_operations ordinary_file_iops;
static const struct file_operations ordinary_dir_fops;
static const struct file_operations ordinary_file_fops;

static struct inode *tidefs_ordinary_iget(struct super_block *sb, u64 n)
{
	struct tidefs_ordinary_attr a;
	struct inode *inode = iget_locked(sb, n);
	int rc;

	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode_state_read_once(inode) & I_NEW))
		return inode;
	rc = tidefs_ordinary_attr(sb->s_fs_info, n, &a);
	if (rc) {
		iget_failed(inode);
		return ERR_PTR(rc);
	}
	inode->i_mode = a.mode;
	i_uid_write(inode, a.uid);
	i_gid_write(inode, a.gid);
	set_nlink(inode, a.links);
	i_size_write(inode, a.size);
	inode->i_blocks = a.blocks;
	inode_set_atime_to_ts(inode, ns_to_timespec64(a.times[0]));
	inode_set_mtime_to_ts(inode, ns_to_timespec64(a.times[1]));
	inode_set_ctime_to_ts(inode, ns_to_timespec64(a.times[2]));
	inode->i_op = S_ISDIR(a.mode) ? &ordinary_dir_iops : &ordinary_file_iops;
	inode->i_fop = S_ISDIR(a.mode) ? &ordinary_dir_fops : &ordinary_file_fops;
	unlock_new_inode(inode);
	return inode;
}

static struct dentry *tidefs_ordinary_find(struct inode *parent, struct dentry *dentry,
					  unsigned int flags)
{
	struct super_block *sb = parent->i_sb;
	u64 n;
	int rc = tidefs_ordinary_lookup(sb->s_fs_info, parent->i_ino,
					dentry->d_name.name, dentry->d_name.len, &n);

	if (rc)
		return ERR_PTR(rc);
	return d_splice_alias(n ? tidefs_ordinary_iget(sb, n) : NULL, dentry);
}

static int tidefs_ordinary_list(struct file *f, struct dir_context *ctx)
{
	struct inode *dir = file_inode(f);

	if (ctx->pos < 0)
		return -EINVAL;
	if (!dir_emit_dots(f, ctx))
		return 0;
	for (;;) {
		const u8 *name;
		u64 child;
		u32 kind;
		int len;

		if ((u64)ctx->pos - 2 > SIZE_MAX)
			return 0;
		len = tidefs_ordinary_dirent(dir->i_sb->s_fs_info, dir->i_ino,
					    ctx->pos - 2, &child, &kind, &name);
		if (len <= 0)
			return len;
		if (!dir_emit(ctx, name, len, child, kind == 1 ? DT_DIR : DT_REG))
			return 0;
		ctx->pos++;
	}
}

static int tidefs_ordinary_stat(struct mnt_idmap *idmap, const struct path *path,
			       struct kstat *stat, u32 mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct tidefs_ordinary_attr attr;
	int rc;

	generic_fillattr(idmap, mask, inode, stat);
	if (!(mask & STATX_BTIME))
		return 0;
	rc = tidefs_ordinary_attr(inode->i_sb->s_fs_info, inode->i_ino, &attr);
	if (rc)
		return rc;
	stat->btime = ns_to_timespec64(attr.times[3]);
	stat->result_mask |= STATX_BTIME;
	return 0;
}

static ssize_t tidefs_ordinary_read(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	ssize_t total = 0;

	if (iocb->ki_pos < 0 || (iocb->ki_flags & IOCB_DIRECT))
		return -EINVAL;
	while (iov_iter_count(to)) {
		const u8 *bytes;
		size_t copied;
		ssize_t n = tidefs_ordinary_segment(inode->i_sb->s_fs_info, inode->i_ino,
						   iocb->ki_pos, iov_iter_count(to), &bytes);

		if (n <= 0)
			return total ? total : n;
		copied = bytes ? copy_to_iter(bytes, n, to) : iov_iter_zero(n, to);
		iocb->ki_pos += copied;
		total += copied;
		if (copied != n)
			return total ? total : -EFAULT;
	}
	return total;
}

static const struct inode_operations ordinary_dir_iops = {
	.lookup = tidefs_ordinary_find,
	.getattr = tidefs_ordinary_stat,
};
static const struct inode_operations ordinary_file_iops = {
	.getattr = tidefs_ordinary_stat,
};
static const struct file_operations ordinary_dir_fops = {
	.owner = THIS_MODULE,
	.llseek = generic_file_llseek,
	.iterate_shared = tidefs_ordinary_list,
	.read = generic_read_dir,
};
static const struct file_operations ordinary_file_fops = {
	.owner = THIS_MODULE,
	.llseek = generic_file_llseek,
	.read_iter = tidefs_ordinary_read,
	.fsync = noop_fsync,
};
static const struct super_operations tidefs_ordinary_sops = {
	.statfs = simple_statfs,
};

static int tidefs_ordinary_fill(struct super_block *sb, struct fs_context *fc)
{
	struct tidefs_posix_vfs_fs_context *args = fc->fs_private;
	struct inode *root;

	sb->s_op = &tidefs_ordinary_sops;
	sb->s_fs_info = args->ordinary_state;
	args->ordinary_state = NULL;
	sb->s_flags |= SB_RDONLY | SB_NOATIME;
	sb->s_magic = 0x54494445;
	sb->s_blocksize = 4096;
	sb->s_blocksize_bits = 12;
	sb->s_maxbytes = MAX_LFS_FILESIZE;
	sb->s_time_gran = 1;
	root = tidefs_ordinary_iget(sb, 1);
	if (IS_ERR(root))
		return PTR_ERR(root);
	sb->s_root = d_make_root(root);
	return sb->s_root ? 0 : -ENOMEM;
}

static void tidefs_ordinary_kill(struct super_block *sb)
{
	void *state = sb->s_fs_info;

	kill_anon_super(sb);
	tidefs_ordinary_close(state);
}
