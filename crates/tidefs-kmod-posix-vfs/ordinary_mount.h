/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Linux projection of a checked ordinary Pool namespace. */
#include <linux/overflow.h>
#include <linux/security.h>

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
int tidefs_ordinary_link_target(const void *mount, u64 ino, const u8 **target,
				size_t *len);
ssize_t tidefs_ordinary_segment(const void *mount, u64 ino, u64 at, size_t len,
				struct iov_iter *to, size_t *copied);
size_t tidefs_ordinary_copy_segment(struct iov_iter *to, const u8 *bytes, size_t len);
bool tidefs_ordinary_clean_readonly(const void *mount);
bool tidefs_ordinary_selected_extent(const void *mount, u64 ino, u64 at,
                                    u64 *begin, u64 *end);

int tidefs_ordinary_edit_detached(const void *mount, u64 ino, u64 at, const u8 *bytes,
                                  size_t len, u64 timestamp, struct tidefs_ordinary_attr *attr);
int tidefs_ordinary_write(const void *mount, u64 ino, u64 at, const u8 *bytes, size_t len,
			  u64 timestamp, bool full_sync);
int tidefs_ordinary_grow(const void *mount, u64 ino, u64 at, const u8 *bytes, size_t len,
			 u64 timestamp, struct tidefs_ordinary_attr *attr);
int tidefs_ordinary_fsync_file(const void *mount, u64 ino, bool datasync);
int tidefs_ordinary_namespace_ready(const void *mount);
int tidefs_ordinary_truncate(const void *mount, u64 ino, u64 eof, s64 stamp,
                             struct tidefs_ordinary_attr *out);
int tidefs_ordinary_set_times(const void *mount, u64 ino, u8 fields, s64 atime,
                              s64 mtime, s64 ctime, struct tidefs_ordinary_attr *out);
int tidefs_ordinary_create(const void *mount, u64 parent, const u8 *name, size_t len,
			 const u8 *link, size_t link_len, u32 mode, u32 uid, u32 gid, s64 stamp, u64 *child,
			 struct tidefs_ordinary_attr *child_attr,
			 struct tidefs_ordinary_attr *parent_attr);

int tidefs_ordinary_rename(const void *mount, u64 parent, u64 destination, u64 child, u64 victim,
                           const u8 *from, size_t from_len, const u8 *to, size_t to_len,
                           s64 stamp, bool exchange, bool victim_write_access,
                           struct tidefs_ordinary_attr *child_attr,
                           struct tidefs_ordinary_attr *parent_attr,
                           struct tidefs_ordinary_attr *destination_attr,
                           struct tidefs_ordinary_attr *victim_attr);

int tidefs_ordinary_link(const void *mount, u64 parent, u64 child,
                         const u8 *name, size_t len, s64 stamp,
                         struct tidefs_ordinary_attr *child_attr,
                         struct tidefs_ordinary_attr *parent_attr);
int tidefs_ordinary_unlink(const void *mount, u64 parent, u64 child,
                           const u8 *name, size_t len, s64 stamp, bool directory,
                           bool write_access, struct tidefs_ordinary_attr *child_attr,
                           struct tidefs_ordinary_attr *parent_attr);
void tidefs_ordinary_evict_detached(const void *mount, u64 ino);

struct tidefs_ordinary_sb {
	struct mutex io;
	void *state;
	bool cache_reads;
};

static struct tidefs_ordinary_sb *tidefs_ordinary_fs(struct super_block *sb)
{
	return sb->s_fs_info;
}

static const void *tidefs_ordinary_state(struct super_block *sb)
{
	return tidefs_ordinary_fs(sb)->state;
}

static const struct inode_operations ordinary_dir_iops;
static const struct inode_operations ordinary_file_iops;
static const struct inode_operations ordinary_symlink_iops;
static const struct file_operations ordinary_dir_fops;
static const struct file_operations ordinary_file_fops;
static const struct address_space_operations ordinary_readonly_aops;

static void tidefs_ordinary_apply(struct inode *inode, const struct tidefs_ordinary_attr *a)
{
	inode->i_mode = a->mode;
	i_uid_write(inode, a->uid);
	i_gid_write(inode, a->gid);
	set_nlink(inode, a->links);
	i_size_write(inode, a->size);
	inode->i_blocks = a->blocks;
	inode_set_atime_to_ts(inode, ns_to_timespec64(a->times[0]));
	inode_set_mtime_to_ts(inode, ns_to_timespec64(a->times[1]));
	inode_set_ctime_to_ts(inode, ns_to_timespec64(a->times[2]));
	if (S_ISLNK(a->mode)) {
		inode->i_op = &ordinary_symlink_iops;
		return;
	}
	inode->i_op = S_ISDIR(a->mode) ? &ordinary_dir_iops : &ordinary_file_iops;
	inode->i_fop = S_ISDIR(a->mode) ? &ordinary_dir_fops : &ordinary_file_fops;
	if (S_ISREG(a->mode) && tidefs_ordinary_fs(inode->i_sb)->cache_reads)
		inode->i_mapping->a_ops = &ordinary_readonly_aops;
}

static struct inode *tidefs_ordinary_iget(struct super_block *sb, u64 n)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	struct tidefs_ordinary_attr a;
	struct inode *inode = iget_locked(sb, n);
	int rc;

	if (!inode)
		return ERR_PTR(-ENOMEM);
	if (!(inode_state_read_once(inode) & I_NEW))
		return inode;
	mutex_lock(&view->io);
	rc = tidefs_ordinary_attr(view->state, n, &a);
	mutex_unlock(&view->io);
	if (rc) {
		iget_failed(inode);
		return ERR_PTR(rc);
	}
	tidefs_ordinary_apply(inode, &a);
	unlock_new_inode(inode);
	return inode;
}

static struct dentry *tidefs_ordinary_find(struct inode *parent, struct dentry *dentry,
					  unsigned int flags)
{
	struct super_block *sb = parent->i_sb;
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	u64 n;
	int rc;

	mutex_lock(&view->io);
	rc = tidefs_ordinary_lookup(view->state, parent->i_ino, dentry->d_name.name,
				   dentry->d_name.len, &n);
	mutex_unlock(&view->io);

	if (rc)
		return ERR_PTR(rc);
	return d_splice_alias(n ? tidefs_ordinary_iget(sb, n) : NULL, dentry);
}

static int tidefs_ordinary_ready(struct super_block *sb)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	int rc;

	mutex_lock(&view->io);
	rc = tidefs_ordinary_namespace_ready(view->state);
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_revalidate(struct inode *parent, const struct qstr *name,
				      struct dentry *entry, unsigned int flags)
{
	int rc;

	if (flags & LOOKUP_RCU)
		return -ECHILD;
	rc = tidefs_ordinary_ready(entry->d_sb);
	return rc ? rc : 1;
}

static const struct dentry_operations tidefs_ordinary_dops = {
	.d_revalidate = tidefs_ordinary_revalidate,
};

static int tidefs_ordinary_open_inode(struct inode *inode, struct file *file)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);
	int rc;

	mutex_lock(&view->io);
	rc = tidefs_ordinary_namespace_ready(view->state);
	if (!rc && (file->f_mode & FMODE_WRITE) && !inode->i_nlink)
		rc = -ENOENT;
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_list(struct file *f, struct dir_context *ctx)
{
	struct inode *dir = file_inode(f);
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(dir->i_sb);
	int rc;

	if (ctx->pos < 0)
		return -EINVAL;
	rc = tidefs_ordinary_ready(dir->i_sb);
	if (rc)
		return rc;
	if (!dir_emit_dots(f, ctx))
		return 0;
	for (;;) {
		const u8 *name;
		u8 local[NAME_MAX];
		u64 child;
		u32 kind;
		int len;

		if ((u64)ctx->pos - 2 > SIZE_MAX)
			return 0;
		mutex_lock(&view->io);
		len = tidefs_ordinary_dirent(view->state, dir->i_ino, ctx->pos - 2,
					     &child, &kind, &name);
		if (len > 0 && len <= sizeof(local))
			memcpy(local, name, len);
		mutex_unlock(&view->io);
		if (len <= 0)
			return len;
		if (len > sizeof(local))
			return -EIO;
		if (!dir_emit(ctx, local, len, child,
			      kind == 1 ? DT_DIR : kind == 3 ? DT_LNK : DT_REG))
			return 0;
		ctx->pos++;
	}
}

static int tidefs_ordinary_stat(struct mnt_idmap *idmap, const struct path *path,
			       struct kstat *stat, u32 mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);
	struct tidefs_ordinary_attr attr;
	int rc;

	mutex_lock(&view->io);
	rc = tidefs_ordinary_attr(view->state, inode->i_ino, &attr);
	if (!rc) {
		generic_fillattr(idmap, mask, inode, stat);
		if (mask & STATX_BTIME) {
			stat->btime = ns_to_timespec64(attr.times[3]);
			stat->result_mask |= STATX_BTIME;
		}
	}
	mutex_unlock(&view->io);
	return rc;
}

size_t tidefs_ordinary_copy_segment(struct iov_iter *to, const u8 *bytes, size_t len)
{
	return bytes ? copy_to_iter(bytes, len, to) : iov_iter_zero(len, to);
}

static ssize_t tidefs_ordinary_read_locked(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	ssize_t total = 0;

	if (iocb->ki_pos < 0 || (iocb->ki_flags & IOCB_DIRECT))
		return -EINVAL;
	while (iov_iter_count(to)) {
		size_t copied = 0;
		ssize_t n = tidefs_ordinary_segment(tidefs_ordinary_state(inode->i_sb), inode->i_ino,
						   iocb->ki_pos, iov_iter_count(to), to, &copied);

		if (n <= 0)
			return total ? total : n;
		iocb->ki_pos += copied;
		total += copied;
		if (copied != n)
			return total ? total : -EFAULT;
	}
	return total;
}

/* The immutable view lets a batch share each verified extent read. None of
 * the locked folios are visible until the complete range is initialized. */
static int ordinary_fill_read_batch(struct address_space *mapping,
                                    loff_t start, size_t len)
{
	struct inode *inode = mapping->host;
	loff_t size = i_size_read(inode);
	size_t in_file = start < size ? min_t(u64, size - start, len) : 0;
	size_t done = 0;
	struct iov_iter to;

	iov_iter_xarray(&to, ITER_DEST, &mapping->i_pages, start, len);
	while (done < in_file) {
		size_t copied = 0;
		ssize_t n = tidefs_ordinary_segment(tidefs_ordinary_state(inode->i_sb),
						   inode->i_ino, start + done,
						   in_file - done, &to, &copied);

		if (n < 0)
			return n;
		if (!n || copied != n)
			return -EIO;
		done += copied;
	}
	if (iov_iter_zero(len - done, &to) != len - done)
		return -EIO;
	return 0;
}

static int ordinary_readonly_read_folio(struct file *file, struct folio *folio)
{
	int rc = ordinary_fill_read_batch(folio->mapping, folio_pos(folio), folio_size(folio));

	if (!rc)
		folio_mark_uptodate(folio);
	folio_unlock(folio);
	return rc;
}

#define ORDINARY_READ_BATCH 32
/* Bound extra speculative cache allocations on scattered reads. */
#define ORDINARY_EXTENT_READ_PAGES 8
static void ordinary_expand_selected_extent(struct readahead_control *rac)
{
	const u64 width = ORDINARY_EXTENT_READ_PAGES * PAGE_SIZE;
	struct inode *inode = rac->mapping->host;
	u64 pos = readahead_pos(rac);
	size_t len = readahead_length(rac);
	u64 batch = round_down(pos, width);
	u64 begin, end;

	if (!len || len >= width ||
	    !tidefs_ordinary_selected_extent(tidefs_ordinary_state(inode->i_sb),
	                                      inode->i_ino, pos, &begin, &end))
		return;

	/* Verification already reads the whole selected extent. Fill this
	 * bounded window of its pages if Linux can lock them. Never extend a
	 * request into a hole, another extent or the padded part of EOF. */
	begin = max(batch, ALIGN(begin, PAGE_SIZE));
	end = min(batch + width, round_down(end, PAGE_SIZE));
	if (begin <= pos && pos <= end && len <= end - pos && end - begin > len)
		readahead_expand(rac, begin, end - begin);
}

static void ordinary_readonly_readahead(struct readahead_control *rac)
{
	struct folio *folios[ORDINARY_READ_BATCH];
	unsigned int i, nr;

	ordinary_expand_selected_extent(rac);
	for (;;) {
		size_t len = 0;
		int rc;

		for (nr = 0; nr < ARRAY_SIZE(folios); nr++) {
			struct folio *folio = readahead_folio(rac);

			if (!folio)
				break;
			folios[nr] = folio;
			len += folio_size(folio);
		}
		if (!nr)
			break;
		rc = ordinary_fill_read_batch(rac->mapping, folio_pos(folios[0]), len);
		for (i = 0; i < nr; i++) {
			if (!rc)
				folio_mark_uptodate(folios[i]);
			folio_unlock(folios[i]);
		}
	}
}

static const struct address_space_operations ordinary_readonly_aops = {
	.read_folio = ordinary_readonly_read_folio,
	.readahead = ordinary_readonly_readahead,
};

static ssize_t tidefs_ordinary_read(struct kiocb *iocb, struct iov_iter *to)
{
	struct super_block *sb = file_inode(iocb->ki_filp)->i_sb;
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	ssize_t rc;

	if (view->cache_reads) {
		if (iocb->ki_pos < 0 || (iocb->ki_flags & IOCB_DIRECT))
			return -EINVAL;
		return generic_file_read_iter(iocb, to);
	}
	if (sb_rdonly(sb))
		return tidefs_ordinary_read_locked(iocb, to);
	mutex_lock(&view->io);
	rc = tidefs_ordinary_read_locked(iocb, to);
	mutex_unlock(&view->io);
	return rc;
}

/* Overwrites use the bounded O_DSYNC log. EOF growth publishes a complete
 * successor before returning; a large request consumes at most one grain. */
#define TIDEFS_ORDINARY_GROW_MAX (128 * 1024) /* growth.rs: GRAIN */
static ssize_t tidefs_ordinary_write_iter(struct kiocb *iocb, struct iov_iter *from)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct super_block *sb = inode->i_sb;
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	struct tidefs_ordinary_attr attr;
	size_t len = iov_iter_count(from);
	u8 *bytes;
	u64 now;
	ssize_t rc;
	bool grow, detached, full_sync = iocb->ki_flags & IOCB_SYNC;

	if (sb_rdonly(sb))
		return -EROFS;
	if (iocb->ki_pos < 0 ||
	    (iocb->ki_flags & (IOCB_DIRECT | IOCB_NOWAIT)))
		return -EOPNOTSUPP;
	if (!len)
		return 0;
	inode_lock(inode);
	/* VFS unlink serializes with inode_lock; only a published pin sets this. */
	detached = inode->i_private != NULL;
	if (detached && (iocb->ki_flags & IOCB_APPEND)) {
		rc = -EOPNOTSUPP;
		goto unlock;
	}
	/* Linux has resolved the per-call flags. It selects EOF here, while
	 * the same inode lock covers all alias writes and the size update.
	 */
	rc = generic_write_checks(iocb, from);
	if (rc <= 0)
		goto unlock;
	/* Zero cached blocks only choose the lane. Rust must admit the
	 * selected zero-row layout and allocation map before publishing.
	 */
	grow = !i_size_read(inode) || iocb->ki_pos == i_size_read(inode) ||
	       !inode->i_blocks;
	if (!grow && !detached && (rc != len || len > 4096 ||
		      !(iocb->ki_flags & (IOCB_DSYNC | IOCB_SYNC)))) {
		rc = -EOPNOTSUPP;
		goto unlock;
	}
	len = (grow || detached) ? min_t(size_t, rc, TIDEFS_ORDINARY_GROW_MAX) : len;
	bytes = kvmalloc(len, GFP_KERNEL);
	if (!bytes) {
		rc = -ENOMEM;
		goto unlock;
	}
	if (!copy_from_iter_full(bytes, len, from)) {
		rc = -EFAULT;
		goto free;
	}
	mutex_lock(&view->io);
	now = ktime_get_real_ns();
	if (detached) {
		rc = tidefs_ordinary_edit_detached(view->state, inode->i_ino,
						  iocb->ki_pos, bytes, len, now, &attr);
		if (!rc) {
			i_size_write(inode, attr.size);
			inode->i_blocks = attr.blocks;
			now = attr.times[1];
		}
	} else if (grow) {
		/* This path already selects and re-admits the full root,
		 * including inode size and times, for every successful write.
		 */
		rc = tidefs_ordinary_grow(view->state, inode->i_ino, iocb->ki_pos, bytes, len, now, &attr);
		if (!rc) {
			i_size_write(inode, attr.size);
			inode->i_blocks = attr.blocks;
			now = attr.times[1];
		}
	} else {
		rc = tidefs_ordinary_write(view->state, inode->i_ino, iocb->ki_pos, bytes, len, now, full_sync);
	}
	if (!rc) {
		inode_set_mtime_to_ts(inode, ns_to_timespec64(now));
		inode_set_ctime_to_ts(inode, ns_to_timespec64(now));
		iocb->ki_pos += len;
		rc = len;
	} else {
		iov_iter_revert(from, len);
	}
	mutex_unlock(&view->io);
free:
	kvfree(bytes);
unlock:
	inode_unlock(inode);
	return rc;
}

static int tidefs_ordinary_fsync(struct file *file, loff_t start, loff_t end, int datasync)
{
	struct inode *inode = file_inode(file);
	struct super_block *sb = inode->i_sb;
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	int rc;

	if (sb_rdonly(sb))
		return 0;
	mutex_lock(&view->io);
	/* Successful namespace edits already publish their durable root.
	 * Directory sync checks the live fence, not unrelated file data.
	 */
	if (S_ISDIR(inode->i_mode) || inode->i_private)
		rc = tidefs_ordinary_namespace_ready(view->state);
	else
		rc = tidefs_ordinary_fsync_file(view->state, inode->i_ino, datasync != 0);
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_refuse_setattr(struct mnt_idmap *idmap,
					 struct dentry *dentry, struct iattr *attrs)
{
	return -EOPNOTSUPP;
}

/* notify_change has resolved NOW using the filesystem clock and kept an
 * omitted field out of ia_valid. Check the signed nanosecond wire range. */
static bool tidefs_ordinary_ns(struct timespec64 ts, s64 *ns)
{
	s64 seconds = ts.tv_sec;
	s64 remainder = ts.tv_nsec;
	s64 base;

	/* Normalize toward zero before multiplication so S64_MIN also fits. */
	if (seconds < 0) {
		seconds++;
		remainder -= NSEC_PER_SEC;
	}
	return !check_mul_overflow(seconds, (s64)NSEC_PER_SEC, &base) &&
	       !check_add_overflow(base, remainder, ns);
}

static int tidefs_ordinary_resize_detached(struct mnt_idmap *idmap,
                                           struct dentry *dentry, struct iattr *attrs)
{
	const unsigned int allowed = ATTR_SIZE | ATTR_MTIME | ATTR_CTIME | ATTR_FILE;
	struct inode *inode = d_inode(dentry);
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);
	struct tidefs_ordinary_attr applied;
	int rc;

	if (!inode->i_private || (attrs->ia_valid & ~allowed) ||
	    !(attrs->ia_valid & ATTR_FILE) || !(attrs->ia_file->f_mode & FMODE_WRITE))
		return -EOPNOTSUPP;
	rc = setattr_prepare(idmap, dentry, attrs);
	if (rc)
		return rc;
	mutex_lock(&view->io);
	rc = tidefs_ordinary_edit_detached(view->state, inode->i_ino, attrs->ia_size,
					   NULL, 0, ktime_get_real_ns(), &applied);
	if (!rc) {
		i_size_write(inode, applied.size);
		inode->i_blocks = applied.blocks;
		inode_set_mtime_to_ts(inode, ns_to_timespec64(applied.times[1]));
		inode_set_ctime_to_ts(inode, ns_to_timespec64(applied.times[2]));
	}
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_truncate_named(struct mnt_idmap *idmap,
                                          struct dentry *dentry, struct iattr *attrs)
{
	const unsigned int allowed = ATTR_SIZE | ATTR_MTIME | ATTR_CTIME | ATTR_FILE | ATTR_OPEN;
	struct inode *inode = d_inode(dentry);
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);
	struct tidefs_ordinary_attr applied;
	s64 stamp;
	int rc;

	/* notify_change supplies the resolved clock, also for pathname truncate.
	 * Do not turn privilege stripping or a combined metadata edit into a
	 * size-only operation. Linux has already checked O_TRUNC write access.
	 */
	if (attrs->ia_size < 0 || (attrs->ia_valid & ~allowed) ||
	    (inode->i_mode & (S_ISUID | S_ISGID)) ||
	    ((attrs->ia_valid & ATTR_OPEN) && !(attrs->ia_valid & ATTR_FILE)) ||
	    ((attrs->ia_valid & ATTR_FILE) && !(attrs->ia_valid & ATTR_OPEN) &&
	     !(attrs->ia_file->f_mode & FMODE_WRITE)))
		return -EOPNOTSUPP;
	rc = setattr_prepare(idmap, dentry, attrs);
	if (rc)
		return rc;
	if (!tidefs_ordinary_ns(attrs->ia_ctime, &stamp))
		return -EOVERFLOW;
	mutex_lock(&view->io);
	rc = tidefs_ordinary_truncate(view->state, inode->i_ino, attrs->ia_size, stamp, &applied);
	if (!rc) {
		i_size_write(inode, applied.size);
		inode->i_blocks = applied.blocks;
		inode_set_mtime_to_ts(inode, ns_to_timespec64(applied.times[1]));
		inode_set_ctime_to_ts(inode, ns_to_timespec64(applied.times[2]));
	}
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_set_file_times(struct mnt_idmap *idmap,
                                           struct dentry *dentry, struct iattr *attrs)
{
	const unsigned int allowed = ATTR_ATIME | ATTR_MTIME | ATTR_CTIME |
		ATTR_ATIME_SET | ATTR_MTIME_SET | ATTR_TIMES_SET | ATTR_TOUCH | ATTR_FILE;
	struct inode *inode = d_inode(dentry);
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);
	struct tidefs_ordinary_attr applied;
	s64 atime = 0, mtime = 0, ctime;
	u8 fields = 0;
	int rc;

	if (sb_rdonly(inode->i_sb))
		return -EROFS;
	if (attrs->ia_valid & ATTR_SIZE)
		return inode->i_private ? tidefs_ordinary_resize_detached(idmap, dentry, attrs)
			: tidefs_ordinary_truncate_named(idmap, dentry, attrs);
	if ((attrs->ia_valid & ~allowed) || !(attrs->ia_valid & ATTR_CTIME) ||
	    !(attrs->ia_valid & (ATTR_ATIME | ATTR_MTIME)) ||
	    !(attrs->ia_valid & (ATTR_TOUCH | ATTR_TIMES_SET)))
		return -EOPNOTSUPP;
	rc = setattr_prepare(idmap, dentry, attrs);
	if (rc)
		return rc;
	if (attrs->ia_valid & ATTR_ATIME) {
		if (!tidefs_ordinary_ns(attrs->ia_atime, &atime))
			return -EOVERFLOW;
		fields |= 1;
	}
	if (attrs->ia_valid & ATTR_MTIME) {
		if (!tidefs_ordinary_ns(attrs->ia_mtime, &mtime))
			return -EOVERFLOW;
		fields |= 2;
	}
	if (!tidefs_ordinary_ns(attrs->ia_ctime, &ctime))
		return -EOVERFLOW;
	mutex_lock(&view->io);
	rc = tidefs_ordinary_set_times(view->state, inode->i_ino, fields,
	                               atime, mtime, ctime, &applied);
	if (!rc) {
		inode_set_atime_to_ts(inode, ns_to_timespec64(applied.times[0]));
		inode_set_mtime_to_ts(inode, ns_to_timespec64(applied.times[1]));
		inode_set_ctime_to_ts(inode, ns_to_timespec64(applied.times[2]));
	}
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_refuse_security_xattrs(struct inode *inode,
						   const struct xattr *xattrs, void *data)
{
	return xattrs[0].name ? -EOPNOTSUPP : 0;
}

static int tidefs_ordinary_create_inode(struct mnt_idmap *idmap,
				       struct inode *parent, struct dentry *dentry,
				       umode_t mode, const char *target, size_t target_len)
{
	struct super_block *sb = parent->i_sb;
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);
	struct tidefs_ordinary_attr child, prior;
	struct inode *inode;
	u64 number;
	int rc;

	if (sb_rdonly(sb))
		return -EROFS;
	/* Reserve the Linux inode before the durable operation. The VFS
	 * holds the parent's exclusive lock until this dentry is installed. */
	inode = new_inode(sb);
	if (!inode)
		return -ENOMEM;
	inode_init_owner(idmap, inode, parent, mode);
	rc = security_inode_init_security(inode, parent, &dentry->d_name,
					  tidefs_ordinary_refuse_security_xattrs, NULL);
	if (rc)
		goto fail;
	mutex_lock(&view->io);
	rc = tidefs_ordinary_create(view->state, parent->i_ino, dentry->d_name.name,
				  dentry->d_name.len, (const u8 *)target, target_len,
				  inode->i_mode, i_uid_read(inode),
				  i_gid_read(inode), ktime_get_real_ns(), &number, &child, &prior);
	if (!rc) {
		inode->i_ino = number;
		tidefs_ordinary_apply(inode, &child);
		set_nlink(parent, prior.links);
		i_size_write(parent, prior.size);
		inode_set_mtime_to_ts(parent, ns_to_timespec64(prior.times[1]));
		inode_set_ctime_to_ts(parent, ns_to_timespec64(prior.times[2]));
		insert_inode_hash(inode);
		d_instantiate(dentry, inode);
	}
	mutex_unlock(&view->io);
	if (!rc)
		return 0;
fail:
	iput(inode);
	return rc;
}

static struct dentry *tidefs_ordinary_mkdir_inode(struct mnt_idmap *idmap,
						  struct inode *parent, struct dentry *dentry,
						  umode_t mode)
{
	int rc = tidefs_ordinary_create_inode(idmap, parent, dentry, (mode & ~S_IFMT) | S_IFDIR, NULL, 0);

	return rc ? ERR_PTR(rc) : NULL;
}

static int tidefs_ordinary_create_file(struct mnt_idmap *idmap,
				       struct inode *parent, struct dentry *dentry,
				       umode_t mode)
{
	return tidefs_ordinary_create_inode(idmap, parent, dentry, (mode & ~S_IFMT) | S_IFREG, NULL, 0);
}

static int tidefs_ordinary_create_symlink(struct mnt_idmap *idmap,
					 struct inode *dir, struct dentry *entry,
					 const char *target)
{
	return tidefs_ordinary_create_inode(idmap, dir, entry, S_IFLNK | 0777,
				    target, strlen(target));
}

/* VFS holds both parents exclusively and updates the dcache on success. */
static int tidefs_ordinary_rename_inode(struct mnt_idmap *idmap, struct inode *old_dir,
                                       struct dentry *from, struct inode *new_dir,
                                       struct dentry *to, unsigned int flags)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(old_dir->i_sb);
	struct inode *source = d_inode(from);
	struct inode *victim = d_inode(to);
	struct tidefs_ordinary_attr child, parent, destination, displaced;
	bool directory = S_ISDIR(source->i_mode);
	bool exchange = flags & RENAME_EXCHANGE;
	int rc;

	if (sb_rdonly(old_dir->i_sb))
		return -EROFS;
	if (exchange) {
		if (flags != RENAME_EXCHANGE)
			return -EINVAL;
		if (!victim)
			return -ENOENT;
		if (source == victim)
			return 0;
	} else {
		if (flags & ~RENAME_NOREPLACE || !(S_ISREG(source->i_mode) || directory))
			return -EOPNOTSUPP;
		if (victim && flags & RENAME_NOREPLACE)
			return -EEXIST;
		if (victim && !(directory ? S_ISDIR(victim->i_mode) : S_ISREG(victim->i_mode)))
			return -EOPNOTSUPP;
	}
	mutex_lock(&view->io);
	rc = tidefs_ordinary_rename(view->state, old_dir->i_ino, new_dir->i_ino,
				   source->i_ino,
				   victim ? victim->i_ino : 0,
				   from->d_name.name, from->d_name.len,
				   to->d_name.name, to->d_name.len, ktime_get_real_ns(),
				   exchange, victim && atomic_read(&victim->i_writecount) > 0,
				   &child, &parent, &destination, &displaced);
	if (!rc) {
		if (victim) {
			if (exchange || displaced.links) {
				set_nlink(victim, displaced.links);
			} else {
				clear_nlink(victim);
				victim->i_private = view;
			}
			inode_set_ctime_to_ts(victim, ns_to_timespec64(displaced.times[2]));
		}
		i_size_write(old_dir, parent.size);
		if (directory || exchange)
			set_nlink(old_dir, parent.links);
		if (old_dir != new_dir) {
			if (directory || exchange)
				set_nlink(new_dir, destination.links);
			i_size_write(new_dir, destination.size);
			inode_set_mtime_to_ts(new_dir, ns_to_timespec64(destination.times[1]));
			inode_set_ctime_to_ts(new_dir, ns_to_timespec64(destination.times[2]));
		}
		inode_set_ctime_to_ts(source, ns_to_timespec64(child.times[2]));
		inode_set_mtime_to_ts(old_dir, ns_to_timespec64(parent.times[1]));
		inode_set_ctime_to_ts(old_dir, ns_to_timespec64(parent.times[2]));
	}
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_remove_inode(struct inode *dir, struct dentry *entry,
					bool directory)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(dir->i_sb);
	struct inode *victim = d_inode(entry);
	struct tidefs_ordinary_attr child, parent;
	int rc;

	if (sb_rdonly(dir->i_sb))
		return -EROFS;
	if (directory ? !S_ISDIR(victim->i_mode) :
	    !(S_ISREG(victim->i_mode) || (S_ISLNK(victim->i_mode) && victim->i_nlink == 1)))
		return -EOPNOTSUPP;
	mutex_lock(&view->io);
	rc = tidefs_ordinary_unlink(view->state, dir->i_ino, victim->i_ino,
				   entry->d_name.name, entry->d_name.len,
				   ktime_get_real_ns(), directory,
				   atomic_read(&victim->i_writecount) > 0,
				   &child, &parent);
	if (!rc) {
		if (child.links) {
			set_nlink(victim, child.links);
		} else {
			clear_nlink(victim);
			victim->i_private = view;
		}
		i_size_write(dir, parent.size);
		if (directory)
			set_nlink(dir, parent.links);
		inode_set_ctime_to_ts(victim, ns_to_timespec64(child.times[2]));
		inode_set_mtime_to_ts(dir, ns_to_timespec64(parent.times[1]));
		inode_set_ctime_to_ts(dir, ns_to_timespec64(parent.times[2]));
	}
	mutex_unlock(&view->io);
	return rc;
}

static int tidefs_ordinary_unlink_inode(struct inode *dir, struct dentry *entry)
{
	return tidefs_ordinary_remove_inode(dir, entry, false);
}

static int tidefs_ordinary_rmdir_inode(struct inode *dir, struct dentry *entry)
{
	return tidefs_ordinary_remove_inode(dir, entry, true);
}

static void tidefs_ordinary_evict(struct inode *inode)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);

	truncate_inode_pages_final(&inode->i_data);
	clear_inode(inode);
	if (inode->i_private) {
		mutex_lock(&view->io);
		tidefs_ordinary_evict_detached(view->state, inode->i_ino);
		inode->i_private = NULL;
		mutex_unlock(&view->io);
	}
}

static int tidefs_ordinary_link_inode(struct dentry *from, struct inode *dir,
                                     struct dentry *to)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(dir->i_sb);
	struct inode *inode = d_inode(from);
	struct tidefs_ordinary_attr child, parent;
	int rc;

	if (!S_ISREG(inode->i_mode))
		return -EOPNOTSUPP;
	mutex_lock(&view->io);
	if (!inode->i_nlink) {
		rc = -ENOENT;
		goto unlock;
	}
	rc = tidefs_ordinary_link(view->state, dir->i_ino, inode->i_ino,
	                          to->d_name.name, to->d_name.len, ktime_get_real_ns(),
	                          &child, &parent);
	if (!rc) {
		set_nlink(inode, child.links);
		inode_set_ctime_to_ts(inode, ns_to_timespec64(child.times[2]));
		i_size_write(dir, parent.size);
		inode_set_mtime_to_ts(dir, ns_to_timespec64(parent.times[1]));
		inode_set_ctime_to_ts(dir, ns_to_timespec64(parent.times[2]));
		ihold(inode);
		d_instantiate(to, inode);
	}
unlock:
	mutex_unlock(&view->io);
	return rc;
}

static const char *tidefs_ordinary_get_link(struct dentry *dentry,
					    struct inode *inode, struct delayed_call *done)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(inode->i_sb);
	const u8 *target;
	char *copy = NULL;
	size_t len;
	int rc;

	if (!dentry)
		return ERR_PTR(-ECHILD);
	/* Publication may replace the current graph before Linux finishes
	 * resolving this path. Copy the checked spelling under the I/O mutex.
	 */
	mutex_lock(&view->io);
	rc = tidefs_ordinary_link_target(view->state, inode->i_ino, &target, &len);
	if (!rc)
		copy = kmemdup(target, len, GFP_NOFS);
	mutex_unlock(&view->io);
	if (rc)
		return ERR_PTR(rc);
	if (!copy)
		return ERR_PTR(-ENOMEM);
	set_delayed_call(done, kfree_link, copy);
	return copy;
}

static const struct inode_operations ordinary_symlink_iops = {
	.get_link = tidefs_ordinary_get_link,
	.getattr = tidefs_ordinary_stat,
	.setattr = tidefs_ordinary_refuse_setattr,
};

static const struct inode_operations ordinary_dir_iops = {
	.create = tidefs_ordinary_create_file,
	.mkdir = tidefs_ordinary_mkdir_inode,
	.symlink = tidefs_ordinary_create_symlink,
	.lookup = tidefs_ordinary_find,
	.rename = tidefs_ordinary_rename_inode,
	.link = tidefs_ordinary_link_inode,
	.unlink = tidefs_ordinary_unlink_inode,
	.rmdir = tidefs_ordinary_rmdir_inode,
	.getattr = tidefs_ordinary_stat,
	.setattr = tidefs_ordinary_refuse_setattr,
};
static const struct inode_operations ordinary_file_iops = {
	.getattr = tidefs_ordinary_stat,
	.setattr = tidefs_ordinary_set_file_times,
};
static const struct file_operations ordinary_dir_fops = {
	.owner = THIS_MODULE,
	.open = tidefs_ordinary_open_inode,
	.llseek = generic_file_llseek,
	.iterate_shared = tidefs_ordinary_list,
	.read = generic_read_dir,
	.fsync = tidefs_ordinary_fsync,
};
static const struct file_operations ordinary_file_fops = {
	.owner = THIS_MODULE,
	.open = tidefs_ordinary_open_inode,
	.llseek = generic_file_llseek,
	.read_iter = tidefs_ordinary_read,
	.write_iter = tidefs_ordinary_write_iter,
	.fsync = tidefs_ordinary_fsync,
};
static const struct super_operations tidefs_ordinary_sops = {
	.statfs = simple_statfs,
	.evict_inode = tidefs_ordinary_evict,
};

static int tidefs_ordinary_fill(struct super_block *sb, struct fs_context *fc)
{
	struct tidefs_posix_vfs_fs_context *args = fc->fs_private;
	struct inode *root;
	struct tidefs_ordinary_sb *view = kzalloc(sizeof(*view), GFP_KERNEL);
	int rc;

	if (!view)
		return -ENOMEM;
	mutex_init(&view->io);
	view->state = args->ordinary_state;
	view->cache_reads = sb_rdonly(sb) && tidefs_ordinary_clean_readonly(view->state);
	args->ordinary_state = NULL;
	sb->s_op = &tidefs_ordinary_sops;
	sb->s_fs_info = view;
	sb->s_flags |= SB_NOATIME;
	sb->s_magic = 0x54494445;
	sb->s_blocksize = 4096;
	sb->s_blocksize_bits = 12;
	sb->s_maxbytes = MAX_LFS_FILESIZE;
	sb->s_time_gran = 1;
	if (view->cache_reads) {
		rc = super_setup_bdi(sb);
		if (rc)
			return rc;
	}
	if (!sb_rdonly(sb))
		set_default_d_op(sb, &tidefs_ordinary_dops);
	root = tidefs_ordinary_iget(sb, 1);
	if (IS_ERR(root))
		return PTR_ERR(root);
	sb->s_root = d_make_root(root);
	return sb->s_root ? 0 : -ENOMEM;
}

static void tidefs_ordinary_kill(struct super_block *sb)
{
	struct tidefs_ordinary_sb *view = tidefs_ordinary_fs(sb);

	kill_anon_super(sb);
	tidefs_ordinary_close(view->state);
	kfree(view);
}
