// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Private canonical superblocks. No legacy global engine context. */
#include <linux/pagemap.h>
#include <linux/sched/mm.h>
#include <linux/workqueue.h>
#include "canonical_file.h"

#define TC_NAMES 14 /* floor((4032 - 24) / 272) */
struct tc_file {
	u8 *detached; /* private payload; never an on-disk binding */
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
	struct mutex io;
	void *writer;
	bool writable, fenced;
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
struct tc_updated { u64 offset, version; u8 digest[32]; };
extern int tc_writer_open(void *ctx, u64 capacity, const u8 *arg, size_t len, int recover, void **out);
extern void tc_writer_drop(void *state);
extern int tc_writer_edit(void *state, u64 ino, const u8 *bytes, size_t len, size_t offset, size_t expected_size, struct tc_updated *out);
extern int tc_detached_edit(u8 *buffer, size_t old_len, const u8 *data, size_t len, size_t offset);
extern int tc_writer_create(void *state, const u8 *name, size_t len, u64 max_ino,
			    struct tc_updated *out);
extern int tc_writer_names(void *state, const u8 *from, size_t from_len,
			    const u8 *to, size_t to_len, u64 source, u64 target, int mode);
extern int tc_writer_sync(void *state);
int tc_put(void *ctx, u64 offset, const u8 *sector);
int tc_sync(void *ctx);
int tc_check_wb_error(void *ctx);

int tc_put(void *ctx, u64 offset, const u8 *sector)
{
	struct tc_mount *m = ctx;
	loff_t pos = offset;

	if (!m->writable || m->capacity < 4096 || offset > m->capacity - 4096 ||
	    (offset & 4095) || m->capacity != i_size_read(file_inode(m->member)))
		return -EIO;
	return kernel_write(m->member, sector, 4096, &pos) == 4096 ? 0 : -EIO;
}

int tc_sync(void *ctx)
{
	struct tc_mount *m = ctx;

	return vfs_fsync(m->member, 1);
}

int tc_check_wb_error(void *ctx)
{
	struct tc_mount *m = ctx;

	return file_check_and_advance_wb_err(m->member);
}

struct tc_names_edit {
	const struct qstr *from, *to;
	u64 source, target;
	int mode;
};

struct tc_job {
	struct work_struct work;
	struct tc_mount *m;
	const char *argument;
	bool recover;
	const struct qstr *birth;
	const struct tc_names_edit *names;
	struct tc_file *file;
	const u8 *bytes; /* NULL for resize; otherwise new range bytes */
	size_t len, offset;
	struct tc_updated updated;
	int err;
};

/* The request thread retains the superblock, mutex and data until joined.
 * Walk the graph and issue lower ext4 barriers on a separate kernel stack.
 */
static void tc_work(struct work_struct *work)
{
	struct tc_job *job = container_of(work, struct tc_job, work);
	struct tc_mount *m = job->m;
	unsigned int nofs = memalloc_nofs_save();
	const struct cred *old = override_creds(m->member->f_cred);

	if (job->argument)
		job->err = tc_writer_open(m, m->capacity, job->argument, strlen(job->argument), job->recover, &m->writer);
	else if (job->birth)
		job->err = tc_writer_create(m->writer, job->birth->name, job->birth->len,
					     ULONG_MAX, &job->updated);
	else if (job->names) {
		const struct tc_names_edit *r = job->names;

		job->err = tc_writer_names(m->writer, r->from ? r->from->name : NULL, r->from ? r->from->len : 0,
					    r->to ? r->to->name : NULL, r->to ? r->to->len : 0,
					    r->source, r->target, r->mode);
	} else
		job->err = tc_writer_edit(m->writer, job->file->ino, job->bytes,
					  job->len, job->offset, job->file->size,
					  &job->updated);
	revert_creds(old);
	memalloc_nofs_restore(nofs);
}

static int tc_run(struct tc_job *job)
{
	INIT_WORK_ONSTACK(&job->work, tc_work);
	schedule_work(&job->work);
	flush_work(&job->work);
	destroy_work_on_stack(&job->work);
	return job->err;
}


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
/* The inode is pinned and its last unlink/rename is already stable. Start
 * from the verified old frame, or from the previously installed bytes.
 * Nothing in this path can append frames, advance a root, or add a name.
 */
static int tc_edit_detached(struct tc_job *job)
{
	struct tc_mount *m = job->m;
	struct tc_file *f = job->file;
	u8 *first = NULL, *bytes = f->detached;
	int ret;

	if (!bytes) {
		first = kmalloc(4096, GFP_NOFS);
		if (!first)
			return -ENOMEM;
		ret = tidefs_canon_sector(m, f->offset, first);
		if (!ret)
			ret = tidefs_canon_verify(first, m->dataset, f->ino,
						f->version, f->size, f->digest);
		if (ret)
			goto fail;
		memmove(first, first + 64, f->size);
		bytes = first;
	}
	ret = tc_detached_edit(bytes, f->size, job->bytes, job->len, job->offset);
	if (ret < 0)
		goto fail;
	f->detached = bytes;
	return 0;
fail:
	kfree(first);
	return ret;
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
	if (!iov_iter_count(to))
		return 0;
	sector = kmalloc(4096, GFP_NOFS);
	if (!sector)
		return -ENOMEM;
	mutex_lock(&m->io);
	if (m->fenced || (u64)iocb->ki_pos >= f->size) {
		ret = m->fenced ? -EIO : 0;
		mutex_unlock(&m->io);
		goto free;
	}
	n = min_t(size_t, f->size - iocb->ki_pos, iov_iter_count(to));
	if (f->detached) {
		memcpy(sector + 64 + iocb->ki_pos, f->detached + iocb->ki_pos, n);
		ret = 0;
	} else {
		ret = tidefs_canon_sector(m, f->offset, sector);
		if (!ret)
			ret = tidefs_canon_verify(sector, m->dataset, f->ino,
						f->version, f->size, f->digest);
	}
	if (ret && m->writable)
		m->fenced = true;
	mutex_unlock(&m->io);
	if (!ret) {

		ret = copy_to_iter(sector + 64 + iocb->ki_pos, n, to);
		if (ret)
			iocb->ki_pos += ret;
		else
			ret = -EFAULT;
	}
free:
	kfree(sector);
	return ret;
}
static int tc_sync_mount(struct tc_mount *m)
{
	int err;

	if (!m->writable)
		return 0;
	mutex_lock(&m->io);
	err = m->fenced ? -EIO : tc_writer_sync(m->writer);
	if (err)
		m->fenced = true;
	mutex_unlock(&m->io);
	return err;
}
static int tc_fsync(struct file *file, loff_t start, loff_t end, int data_only)
{
	return tc_sync_mount(file_inode(file)->i_sb->s_fs_info);
}
static int tc_sync_fs(struct super_block *sb, int wait)
{
	/* Linux calls wait=0 before the blocking pass. This bounded writer has
	 * no queued writeback, so only the wait=1 pass confirms the exact live
	 * owner and reports a prior fence to syncfs(2).
	 */
	return wait ? tc_sync_mount(sb->s_fs_info) : 0;
}

static ssize_t tc_write(struct kiocb *iocb, struct iov_iter *from)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct tc_mount *m = inode->i_sb->s_fs_info;
	struct tc_file *f = inode->i_private;
	bool append = iocb->ki_flags & IOCB_APPEND;
	struct tc_job job = { .m = m, .file = f };
	struct kiocb check = *iocb;
	size_t n = iov_iter_count(from), copied, limit = inode->i_sb->s_maxbytes;
	size_t start, accepted;
	loff_t allowed;
	u8 *buf;
	ssize_t ret;

	if (!m->writable)
		return -EROFS;
	if (iocb->ki_pos < 0)
		return -EINVAL;
	if (!n)
		return 0;
	n = min(n, limit);
	buf = kmalloc(n, GFP_NOFS);
	if (!buf)
		return -ENOMEM;
	/* Faulting user pages cannot reenter the mount under m->io. Copy a
	 * bounded prefix before the lock; no EOF or receipt is chosen yet. */
	copied = copy_from_iter(buf, n, from);
	mutex_lock(&m->io);
	if (m->fenced) {
		ret = -EIO;
		goto out;
	}
	/* Linux checks the task and filesystem size limits. Selecting append
	 * EOF here also orders the write against truncate and other writers. */
	allowed = n;
	ret = generic_write_checks_count(&check, &allowed);
	if (ret)
		goto out;
	if ((append && check.ki_pos != f->size) || f->size > limit) {
		m->fenced = true;
		ret = -EIO;
		goto out;
	}
	if ((u64)check.ki_pos >= limit) {
		ret = -EFBIG;
		goto out;
	}
	start = check.ki_pos;
	accepted =
#include "native_write_count.inc"
	;
	accepted = min(accepted, (size_t)allowed);
	if (!accepted) {
		ret = copied ? -EFBIG : -EFAULT;
		goto out;
	}
	job.bytes = buf;
	job.offset = start;
	job.len = accepted;
	ret = f->links ? tc_run(&job) : tc_edit_detached(&job);
	if (!ret) {
		if (f->links) {
			f->offset = job.updated.offset;
			f->version = job.updated.version;
			memcpy(f->digest, job.updated.digest, sizeof(f->digest));
		}
		iocb->ki_pos = start + accepted;
		if (iocb->ki_pos > f->size) {
			f->size = iocb->ki_pos;
			i_size_write(inode, f->size);
		}
		ret = accepted;
	} else if (ret != -ENOSPC && ret != -EOVERFLOW &&
		   (f->links || ret != -ENOMEM)) {
		m->fenced = true;
	}
out:
	iov_iter_revert(from, copied - (ret > 0 ? ret : 0));
	mutex_unlock(&m->io);
	kfree(buf);
	return ret;
}

static int tc_setattr(struct mnt_idmap *idmap, struct dentry *entry, struct iattr *attrs)
{
	struct inode *inode = d_inode(entry);
	struct tc_mount *m = inode->i_sb->s_fs_info;
	struct tc_file *f = inode->i_private;
	struct tc_job job = { .m = m, .file = f };
	unsigned int allowed = ATTR_SIZE | ATTR_MTIME | ATTR_CTIME | ATTR_FILE |
			       ATTR_OPEN | ATTR_KILL_SUID | ATTR_KILL_SGID | ATTR_KILL_PRIV;
	int err;

	if (!m->writable)
		return -EROFS;
	if (!(attrs->ia_valid & ATTR_SIZE) || (attrs->ia_valid & ~allowed))
		return -EOPNOTSUPP;
	err = setattr_prepare(idmap, entry, attrs);
	if (err)
		return err;
	if (attrs->ia_size > 4032)
		return -EFBIG;
	job.len = attrs->ia_size;
	/* VFS holds the inode lock. All payload I/O is direct to the verified
	 * frame, not through this inode's page cache. Publish the binding and
	 * the shared Linux inode size together under the I/O mutex.
	 */
	mutex_lock(&m->io);
	if (m->fenced)
		err = -EIO;
	else
		err = f->links ? tc_run(&job) : tc_edit_detached(&job);
	if (!err) {
		if (f->links) {
			f->offset = job.updated.offset;
			f->version = job.updated.version;
			memcpy(f->digest, job.updated.digest, sizeof(f->digest));
		}
		f->size = job.len;
		i_size_write(inode, f->size);
	} else if (err != -ENOSPC && err != -EOVERFLOW &&
		   (f->links || err != -ENOMEM)) {
		m->fenced = true;
	}
	mutex_unlock(&m->io);
	return err;
}

static const struct inode_operations tc_file_iops = {
	.setattr = tc_setattr,
};

static const struct file_operations tc_fops = {
	.owner = THIS_MODULE,
	.read_iter = tc_read,
	.write_iter = tc_write,
	.fsync = tc_fsync,
	.llseek = generic_file_llseek,
};
static void tc_init_regular(struct inode *parent, struct inode *inode, struct tc_file *f)
{
	struct tc_mount *m = parent->i_sb->s_fs_info;

	inode->i_mode = S_IFREG | (m->writable ? 0600 : 0400);
	inode->i_uid = parent->i_uid;
	inode->i_gid = parent->i_gid;
	inode->i_private = f;
	inode->i_op = &tc_file_iops;
	inode->i_fop = &tc_fops;
	i_size_write(inode, f->size);
	set_nlink(inode, f->links);
}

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
			if (n->ino != READ_ONCE(f->ino))
				continue;
			inode = iget_locked(parent->i_sb, f->ino);
			if (!inode)
				return ERR_PTR(-ENOMEM);
			if (inode_state_read_once(inode) & I_NEW) {
				tc_init_regular(parent, inode, f);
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
static int tc_refuse_setattr(struct mnt_idmap *idmap, struct dentry *entry, struct iattr *attrs)
{
	return -EOPNOTSUPP;
}

/* The parent is locked exclusively by VFS. Preallocate the in-memory
 * inode and reserve a projection slot before attempting stable publication.
 * Nothing after the receipt can allocate or fail. */
static int tc_create(struct mnt_idmap *idmap, struct inode *parent,
		     struct dentry *entry, umode_t mode, bool excl)
{
	struct tc_mount *m = parent->i_sb->s_fs_info;
	struct tc_job job = { .m = m, .birth = &entry->d_name };
	struct inode *inode;
	struct tc_file *f;
	struct tc_name *n;
	unsigned int slot;
	int err;

	if (!m->writable)
		return -EROFS;
	/* The admitted format projects mount-owned private regular files. */
	if ((mode & ~S_IFMT) != 0600)
		return -EOPNOTSUPP;
	if (!entry->d_name.len || entry->d_name.len > sizeof(m->name[0].bytes))
		return -ENAMETOOLONG;
	inode = new_inode(parent->i_sb);
	if (!inode)
		return -ENOMEM;
	mutex_lock(&m->io);
	for (slot = 0; slot < m->files && m->file[slot].ino; slot++)
		;
	if (m->fenced)
		err = -EIO;
	else if (m->names == TC_NAMES || slot == TC_NAMES)
		err = -ENOSPC;
	else
		err = tc_run(&job);
	if (err) {
		if (err != -EEXIST && err != -ENOSPC && err != -EOVERFLOW)
			m->fenced = true;
		mutex_unlock(&m->io);
		iput(inode);
		return err;
	}
	/* Birth's data version is also the inode number. The verifier checked
	 * it follows the previous generation and fits the carrier's ino type. */
	f = &m->file[slot];
	*f = (struct tc_file) { .ino = job.updated.version, .offset = job.updated.offset,
			       .version = job.updated.version, .links = 1 };
	memcpy(f->digest, job.updated.digest, sizeof(f->digest));
	if (slot == m->files)
		m->files++;
	n = &m->name[m->names++];
	n->ino = f->ino;
	n->len = entry->d_name.len;
	memcpy(n->bytes, entry->d_name.name, n->len);
	inode->i_ino = f->ino;
	tc_init_regular(parent, inode, f);
	insert_inode_hash(inode);
	d_instantiate(entry, inode);
	mutex_unlock(&m->io);
	return 0;
}

static int tc_name_index(const struct tc_mount *m, const struct qstr *key)
{
	unsigned int i;

	for (i = 0; i < m->names; i++) {
		const struct tc_name *n = &m->name[i];

		if (n->len == key->len && !memcmp(n->bytes, key->name, n->len))
			return i;
	}
	return -1;
}

static void tc_remove_name(struct tc_mount *m, unsigned int at, struct inode *inode)
{
	struct tc_file *f = inode->i_private;

	memmove(&m->name[at], &m->name[at + 1], (m->names - at - 1) * sizeof(m->name[0]));
	m->names--;
	f->links--;
	drop_nlink(inode);
}

static int tc_names_result(struct tc_mount *m, int ret)
{
	if (ret < 0 && ret != -ENOENT && ret != -EEXIST && ret != -ENOSPC && ret != -EOVERFLOW)
		m->fenced = true;
	return ret;
}

static int tc_link(struct dentry *from, struct inode *dir, struct dentry *to)
{
	struct tc_mount *m = dir->i_sb->s_fs_info;
	struct inode *inode = d_inode(from);
	struct tc_file *f = inode->i_private;
	struct tc_names_edit req = { .to = &to->d_name, .source = inode->i_ino, .mode = 3 };
	struct tc_job job = { .m = m, .names = &req };
	struct tc_name *n;
	int ret;

	if (!m->writable)
		return -EROFS;
	if (!req.to->len || req.to->len > sizeof(m->name[0].bytes))
		return -ENAMETOOLONG;
	mutex_lock(&m->io);
	if (m->fenced)
		ret = -EIO;
	else if (!f || !f->links)
		ret = -ENOENT;
	else if (tc_name_index(m, req.to) >= 0)
		ret = -EEXIST;
	else if (m->names == TC_NAMES)
		ret = -ENOSPC;
	else
		ret = tc_names_result(m, tc_run(&job));
	if (!ret) {
		n = &m->name[m->names++];
		n->ino = req.source;
		n->len = req.to->len;
		memcpy(n->bytes, req.to->name, n->len);
		f->links++;
		inc_nlink(inode);
		ihold(inode);
		d_instantiate(to, inode);
	}
	mutex_unlock(&m->io);
	return ret;
}

static int tc_unlink(struct inode *dir, struct dentry *entry)
{
	struct tc_mount *m = dir->i_sb->s_fs_info;
	struct inode *inode = d_inode(entry);
	struct tc_file *f = inode->i_private;
	struct tc_names_edit req = { .from = &entry->d_name, .source = inode->i_ino, .mode = 4 };
	struct tc_job job = { .m = m, .names = &req };
	int ret, at;

	if (!m->writable)
		return -EROFS;
	mutex_lock(&m->io);
	at = tc_name_index(m, req.from);
	if (m->fenced || !f || !f->links || at < 0 || m->name[at].ino != req.source)
		ret = tc_names_result(m, -EIO);
	else
		ret = tc_names_result(m, tc_run(&job));
	if (!ret)
		tc_remove_name(m, at, inode);
	mutex_unlock(&m->io);
	return ret;
}

/* VFS holds the common parent exclusively across rename, versus shared
 * for lookup/iterate. The I/O mutex also excludes payload edits and sync.
 * Do not change dcache bindings here: VFS moves/exchanges the dentries.
 */
static int tc_rename(struct mnt_idmap *idmap, struct inode *old_dir,
		     struct dentry *from, struct inode *new_dir,
		     struct dentry *to, unsigned int flags)
{
	struct tc_mount *m = old_dir->i_sb->s_fs_info;
	struct inode *victim = d_inode(to);
	struct tc_file *dest = victim ? victim->i_private : NULL;
	struct tc_names_edit req = {
		.from = &from->d_name, .to = &to->d_name,
		.source = d_inode(from)->i_ino, .target = victim ? victim->i_ino : 0,
	};
	struct tc_job job = { .m = m, .names = &req };
	int src, dst, effect;

	if (!m->writable)
		return -EROFS;
	if (old_dir != new_dir)
		return -EXDEV;
	switch (flags) {
	case 0: req.mode = 0; break;
	case RENAME_NOREPLACE: req.mode = 1; break;
	case RENAME_EXCHANGE: req.mode = 2; break;
	default: return -EOPNOTSUPP;
	}
	if (!req.to->len || req.to->len > sizeof(m->name[0].bytes))
		return -ENAMETOOLONG;

	mutex_lock(&m->io);
	if (m->fenced) {
		effect = -EIO;
		goto out;
	}
	src = tc_name_index(m, req.from);
	dst = tc_name_index(m, req.to);
	if (src < 0 || m->name[src].ino != req.source ||
	    (dst >= 0 ? m->name[dst].ino : 0) != req.target ||
	    (victim && (!dest || !dest->links))) {
		m->fenced = true;
		effect = -EIO;
		goto out;
	}
	effect = tc_run(&job);
	if (effect == 1) {
		if (dst < 0) {
			m->name[src].len = req.to->len;
			memcpy(m->name[src].bytes, req.to->name, req.to->len);
		} else {
			m->name[dst].ino = req.source;
			tc_remove_name(m, src, victim);
		}
	} else if (effect == 2) {
		m->name[src].ino = req.target;
		m->name[dst].ino = req.source;
	}
	tc_names_result(m, effect);
out:
	mutex_unlock(&m->io);
	return effect < 0 ? effect : 0;
}

static const struct inode_operations tc_dir_iops = {
	.lookup = tc_lookup,
	.create = tc_create,
	.link = tc_link,
	.unlink = tc_unlink,
	.rename = tc_rename,
	.setattr = tc_refuse_setattr,
};
static const struct file_operations tc_dir_fops = {
	.owner = THIS_MODULE,
	.iterate_shared = tc_iterate,
	.fsync = tc_fsync,
	.llseek = generic_file_llseek,
};
static void tc_evict(struct inode *inode)
{
	struct tc_mount *m = inode->i_sb->s_fs_info;
	struct tc_file *f = inode->i_private;

	truncate_inode_pages_final(&inode->i_data);
	clear_inode(inode);
	if (f) {
		mutex_lock(&m->io);
		/* Linked inodes can be looked up again. A detached slot is not
		 * reusable while any descriptor/dentry still holds this inode. */
		if (!f->links) {
			kfree(f->detached);
			f->detached = NULL;
			WRITE_ONCE(f->ino, 0);
		}
		mutex_unlock(&m->io);
	}
}

static const struct super_operations tidefs_canon_sops = {
	.evict_inode = tc_evict,
	.sync_fs = tc_sync_fs,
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
	mutex_init(&m->io);
	m->writable = args->canonical_overwrite;
	m->member = m->writable ? tidefs_claim_member_file(fc->source) : tidefs_pin_member_file(fc->source);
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
	if (m->writable) {
		struct tc_job job = { .m = m, .argument = args->canonical, .recover = args->canonical_recover };

		err = tc_run(&job);
		if (err)
			return err;
	} else {
		sb->s_flags |= SB_RDONLY;
	}
	sb->s_flags |= SB_NOATIME;
	sb->s_magic = 0x54494445;
	sb->s_blocksize = 4096;
	sb->s_blocksize_bits = 12;
	sb->s_maxbytes = 4032;
	root = new_inode(sb);
	if (!root)
		return -ENOMEM;
	root->i_ino = 1;
	inode_init_owner(&nop_mnt_idmap, root, NULL, S_IFDIR | (m->writable ? 0700 : 0500));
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
	if (m && m->writer)
		tc_writer_drop(m->writer);
	if (m && m->member) {
		if (m->writable)
			fput(m->member);
		else
			tidefs_unpin_member_file(m->member);
	}
	kfree(m);
}
