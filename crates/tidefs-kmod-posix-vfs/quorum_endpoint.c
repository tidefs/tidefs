// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Kernel-owned attachment and publication gate. The authenticated holder
 * drives a typed quorum queue, never member I/O or VFS callbacks.
 */
#include <linux/capability.h>
#include <linux/dcache.h>
#include <linux/fs.h>
#include <linux/fs_context.h>
#include <linux/jiffies.h>
#include <linux/kref.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/namei.h>
#include <linux/stat.h>
#include <linux/mutex.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/uio.h>
#include <linux/wait.h>
#include <linux/unaligned.h>
#include "quorum_endpoint.h"

/* The immutable handle is one Format-1 Names frame or less. Account
 * for its 4 KiB allocator class, not only the filled rows. */
#define TQV_NAME_ROW 272
#define TQV_DIRECTORY_ROWS 14
#define TQV_DIRECTORY_HANDLES 64
#define TQV_NODE_DIRECTORY_HANDLES 128
static atomic_t tqv_node_directories = ATOMIC_INIT(0);
struct tqv_directory {
	u32 rows;
	u8 data[TQV_DIRECTORY_ROWS * TQV_NAME_ROW];
};
static_assert(sizeof(struct tqv_directory) <= 4096);

struct tqv_endpoint {
	struct kref refs;
	/* serial orders Linux callbacks. Never needed by STOP or the holder. */
	struct mutex serial, gate;
	wait_queue_head_t changed;
	struct tqv_arm identity;
	struct tqv_message slot, reply;
	atomic_t directories;
	u64 cursor;
	unsigned long expires;
	bool used, attached, stopped, active, taken, staged, ready;
};

static void tqv_free(struct kref *refs)
{
	kvfree(container_of(refs, struct tqv_endpoint, refs));
}

static void tqv_stop_locked(struct tqv_endpoint *ep)
{
	lockdep_assert_held(&ep->gate);
	WRITE_ONCE(ep->stopped, true);
	wake_up_all(&ep->changed);
}

/* Ready does not extend an expired slot, even if its waiter has not run. */
static bool tqv_closed(struct tqv_endpoint *ep)
{
	lockdep_assert_held(&ep->gate);
	if (ep->active && time_after_eq(jiffies, ep->expires))
		tqv_stop_locked(ep);
	return ep->stopped;
}

static int tqv_open(struct inode *inode, struct file *file)
{
	struct tqv_endpoint *ep;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	ep = kvzalloc(sizeof(*ep), GFP_KERNEL);
	if (!ep)
		return -ENOMEM;
	kref_init(&ep->refs);
	atomic_set(&ep->directories, 0);
	mutex_init(&ep->serial);
	mutex_init(&ep->gate);
	init_waitqueue_head(&ep->changed);
	file->private_data = ep;
	return 0;
}

static int tqv_release(struct inode *inode, struct file *file)
{
	struct tqv_endpoint *ep = file->private_data;

	mutex_lock(&ep->gate);
	tqv_stop_locked(ep);
	mutex_unlock(&ep->gate);
	kref_put(&ep->refs, tqv_free);
	return 0;
}

static __poll_t tqv_poll(struct file *f, struct poll_table_struct *poll)
{
	struct tqv_endpoint *ep = f->private_data;
	__poll_t mask = 0;

	poll_wait(f, &ep->changed, poll);
	mutex_lock(&ep->gate);
	if (ep->stopped)
		mask = EPOLLHUP;
	else if (ep->active && !ep->taken)
		mask = EPOLLIN | EPOLLRDNORM;
	mutex_unlock(&ep->gate);
	return mask;
}

static bool tqv_matches(const struct tqv_message *slot, const struct tqv_message *r)
{
	if (slot->incarnation != r->incarnation || slot->ticket != r->ticket ||
	    slot->operation != r->operation || slot->inode != r->inode ||
	    slot->offset != r->offset || slot->count != r->count ||
	    r->bytes > TIDEFS_VFS_QUORUM_PAYLOAD || r->status > MAX_ERRNO)
		return false;
	if (r->status)
		return !r->bytes && !r->found && !r->size && !r->links;
	switch (slot->operation) {
	case TQV_LOOKUP:
	case TQV_INODE:
	case TQV_READ:
		if (!r->found)
			return !r->bytes && !r->size && !r->links;
		if (r->found == 1 || r->found > ULONG_MAX || !r->links ||
		    (slot->operation != TQV_LOOKUP && r->found != slot->inode))
			return false;
		if (slot->operation != TQV_READ)
			return !r->bytes;
		return r->bytes == (r->offset < r->size ?
			min_t(u64, r->count, (u64)r->size - r->offset) : 0);
	case TQV_DIRECTORY:
		return !r->found && !r->size && !r->links &&
		       r->bytes <= TQV_DIRECTORY_ROWS * TQV_NAME_ROW &&
		       r->bytes % TQV_NAME_ROW == 0;
	case TQV_BARRIER:
	case TQV_RENAME:
		return !r->bytes && !r->found && !r->size && !r->links;
	default:
		return false;
	}
}

static long tqv_ioctl(struct file *f, unsigned int cmd, unsigned long arg)
{
	struct tqv_endpoint *ep = f->private_data;
	struct tqv_message *m = NULL;
	struct tqv_arm arm;
	void __user *p = (void __user *)arg;
	long rc = 0;

	if (cmd == TQV_ARM) {
		if (copy_from_user(&arm, p, sizeof(arm)))
			return -EFAULT;
		if (!arm.grant || !arm.incarnation || !arm.applied ||
		    !memchr_inv(arm.pool, 0, sizeof(arm.pool)) ||
		    !memchr_inv(arm.dataset, 0, sizeof(arm.dataset)) ||
		    !memchr_inv(arm.holder, 0, sizeof(arm.holder)) ||
		    !memchr_inv(arm.root, 0, sizeof(arm.root)))
			return -EINVAL;
	} else if (cmd == TQV_TAKE) {
		m = kmalloc(sizeof(*m), GFP_KERNEL);
		if (!m)
			return -ENOMEM;
	} else if (cmd == TQV_STAGE) {
		m = memdup_user(p, sizeof(*m));
		if (IS_ERR(m))
			return PTR_ERR(m);
	}

	/* PUBLISH runs under the authenticated holder interlock. It must not
	 * wait on a Linux consumer, allocate, or access user memory. */
	if (cmd == TQV_PUBLISH) {
		if (!mutex_trylock(&ep->gate))
			return -EAGAIN;
	} else {
		mutex_lock(&ep->gate);
	}
	switch (cmd) {
	case TQV_ARM:
		if (ep->stopped || ep->identity.grant)
			rc = -EBUSY;
		else
			ep->identity = arm;
		break;
	case TQV_TAKE:
		if (tqv_closed(ep))
			rc = -ESHUTDOWN;
		else if (!ep->active || ep->taken)
			rc = -EAGAIN;
		else {
			*m = ep->slot;
			ep->taken = true;
		}
		break;
	case TQV_STAGE:
		if (tqv_closed(ep))
			rc = -ESHUTDOWN;
		else if (!ep->active || !ep->taken || ep->staged || !tqv_matches(&ep->slot, m))
			rc = -ESTALE;
		else {
			ep->reply = *m;
			ep->staged = true;
		}
		break;
	case TQV_PUBLISH:
		if (tqv_closed(ep))
			rc = -ESHUTDOWN;
		else if (!ep->active || !ep->staged || ep->ready || ep->slot.ticket != arg)
			rc = -ESTALE;
		else {
			WRITE_ONCE(ep->ready, true);
			wake_up_all(&ep->changed);
		}
		break;
	case TQV_STOP:
		tqv_stop_locked(ep);
		break;
	case TQV_DRAIN:
		if (!ep->stopped || ep->attached || ep->active)
			rc = -EBUSY;
		break;
	default:
		rc = -ENOTTY;
	}
	mutex_unlock(&ep->gate);
	if (!rc && cmd == TQV_TAKE && copy_to_user(p, m, sizeof(*m))) {
		mutex_lock(&ep->gate);
		tqv_stop_locked(ep);
		mutex_unlock(&ep->gate);
		rc = -EFAULT;
	}
	kfree(m);
	return rc;
}

static const struct file_operations tqv_controller = {
	.owner = THIS_MODULE,
	.open = tqv_open,
	.release = tqv_release,
	.unlocked_ioctl = tqv_ioctl,
	.poll = tqv_poll,
};
static struct miscdevice tqv_control = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "tidefs-vfs-quorum",
	.fops = &tqv_controller,
	.mode = 0600,
};

/* Returns with both locks held only on success. The caller must publish
 * its bounded Linux result before tqv_done(). Never sleep on the transport,
 * userspace page faults, or VFS teardown with the publication gate held.
 */
static int tqv_request(struct tqv_endpoint *ep, u32 op, u64 inode, u64 offset, u32 count,
		       const struct qstr *first, const struct qstr *second)
{
	long waited;
	int rc;

	if (mutex_lock_killable(&ep->serial))
		return -EINTR;
	mutex_lock(&ep->gate);
	if (ep->stopped || !ep->attached) {
		rc = -ESHUTDOWN;
		goto fail;
	}
	if (ep->cursor == ULONG_MAX) {
		tqv_stop_locked(ep);
		rc = -EOVERFLOW;
		goto fail;
	}
	memset(&ep->slot, 0, sizeof(ep->slot));
	ep->slot.incarnation = ep->identity.incarnation;
	ep->slot.ticket = ++ep->cursor;
	ep->slot.operation = op;
	ep->slot.inode = inode;
	ep->slot.offset = offset;
	ep->slot.count = count;
	if (first) {
		memcpy(ep->slot.data, first->name, first->len);
		ep->slot.bytes = first->len;
	}
	if (second) {
		ep->slot.count = second->len;
		memcpy(ep->slot.data + ep->slot.bytes, second->name, second->len);
		ep->slot.bytes += second->len;
	}
	ep->expires = jiffies + 20 * HZ;
	ep->active = true;
	ep->taken = false;
	ep->staged = false;
	WRITE_ONCE(ep->ready, false);
	wake_up_all(&ep->changed);
	mutex_unlock(&ep->gate);
	waited = wait_event_killable_timeout(ep->changed,
		READ_ONCE(ep->stopped) || READ_ONCE(ep->ready), 20 * HZ);
	mutex_lock(&ep->gate);
	if (waited > 0 && !tqv_closed(ep) && ep->ready && !ep->reply.status)
		return 0;
	if (waited <= 0)
		tqv_stop_locked(ep); /* an uncertain edit keeps holder custody */
	rc = ep->stopped ? -EIO : -(int)ep->reply.status;
	ep->active = false;
	ep->staged = false;
	WRITE_ONCE(ep->ready, false);
fail:
	mutex_unlock(&ep->gate);
	mutex_unlock(&ep->serial);
	return rc;
}

static void tqv_done(struct tqv_endpoint *ep)
{
	ep->active = false;
	ep->staged = false;
	WRITE_ONCE(ep->ready, false);
	mutex_unlock(&ep->gate);
	mutex_unlock(&ep->serial);
}

static const struct inode_operations tqv_dir_iops, tqv_file_iops;
static const struct file_operations tqv_dir_fops, tqv_file_fops;
static const struct super_operations tqv_sops;

static struct inode *tqv_inode(struct super_block *sb, u64 id, umode_t mode)
{
	struct inode *inode = iget_locked(sb, id);

	if (!inode || !(inode_state_read_once(inode) & I_NEW))
		return inode;
	inode->i_mode = mode;
	inode->i_uid = GLOBAL_ROOT_UID;
	inode->i_gid = GLOBAL_ROOT_GID;
	inode_set_atime(inode, 0, 0);
	inode_set_mtime(inode, 0, 0);
	inode_set_ctime(inode, 0, 0);
	if (S_ISDIR(mode)) {
		set_nlink(inode, 2);
		inode->i_op = &tqv_dir_iops;
		inode->i_fop = &tqv_dir_fops;
	} else {
		inode->i_op = &tqv_file_iops;
		inode->i_fop = &tqv_file_fops;
	}
	unlock_new_inode(inode);
	return inode;
}

static struct dentry *tqv_lookup(struct inode *dir, struct dentry *dentry, unsigned int flags)
{
	struct tqv_endpoint *ep = dir->i_sb->s_fs_info;
	struct inode *inode = NULL;
	int rc;

	if (dentry->d_name.len > NAME_MAX)
		return ERR_PTR(-ENAMETOOLONG);
	rc = tqv_request(ep, TQV_LOOKUP, 0, 0, 0, &dentry->d_name, NULL);
	if (rc)
		return ERR_PTR(rc);
	if (ep->reply.found) {
		u64 id = ep->reply.found;

		/* Keep the slot reserved, but don't block stop on inode allocation. */
		mutex_unlock(&ep->gate);
		inode = tqv_inode(dir->i_sb, id, S_IFREG | 0600);
		mutex_lock(&ep->gate);
		if (tqv_closed(ep) || !inode) {
			rc = ep->stopped ? -EIO : -ENOMEM;
			tqv_done(ep);
			iput(inode);
			return ERR_PTR(rc);
		}
	}
	/* A named object in this flat slice is always a regular inode. */
	d_add(dentry, inode);
	tqv_done(ep);
	return NULL;
}

static int tqv_revalidate(struct inode *dir, const struct qstr *name,
			  struct dentry *dentry, unsigned int flags)
{
	struct tqv_endpoint *ep = dir->i_sb->s_fs_info;
	struct inode *inode = d_inode(dentry);
	int rc;

	if (flags & LOOKUP_RCU)
		return -ECHILD;
	if (name->len > NAME_MAX)
		return -ENAMETOOLONG;
	rc = tqv_request(ep, TQV_LOOKUP, 0, 0, 0, name, NULL);
	if (rc)
		return rc;
	rc = ep->reply.found == (inode ? inode->i_ino : 0);
	tqv_done(ep);
	return rc;
}

static int tqv_weak_revalidate(struct dentry *dentry, unsigned int flags)
{
	struct inode *inode = d_inode(dentry);
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;
	int rc;

	if (flags & LOOKUP_RCU)
		return -ECHILD;
	/* A pathwalk arriving by mount traversal, dot or dot-dot need not
	 * consult d_revalidate. Refuse an unconfirmed root there too. */
	rc = tqv_request(ep, inode->i_ino == 1 ? TQV_BARRIER : TQV_INODE,
			 inode->i_ino == 1 ? 0 : inode->i_ino, 0, 0, NULL, NULL);
	if (rc)
		return rc;
	rc = inode->i_ino == 1 || ep->reply.found;
	tqv_done(ep);
	return rc;
}

static const struct dentry_operations tqv_dops = {
	.d_revalidate = tqv_revalidate,
	.d_weak_revalidate = tqv_weak_revalidate,
};

static int tqv_permission(struct mnt_idmap *idmap, struct inode *inode, int mask)
{
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;
	int rc;

	if (mask & MAY_NOT_BLOCK)
		return -ECHILD;
	if (READ_ONCE(ep->stopped))
		return -ESHUTDOWN;
	/* Every pathname supplies a validated dentry, and data/metadata have
	 * their own observations. Even the mount root checks when searched. */
	if (inode->i_ino == 1) {
		rc = tqv_request(ep, TQV_BARRIER, 0, 0, 0, NULL, NULL);
		if (rc)
			return rc;
		tqv_done(ep);
	}
	return generic_permission(idmap, inode, mask);
}

static int tqv_getattr(struct mnt_idmap *idmap, const struct path *path,
		       struct kstat *stat, u32 mask, unsigned int flags)
{
	struct inode *inode = d_inode(path->dentry);
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;
	bool dir = inode->i_ino == 1;
	int rc = tqv_request(ep, dir ? TQV_BARRIER : TQV_INODE,
			     dir ? 0 : inode->i_ino, 0, 0, NULL, NULL);

	if (rc)
		return rc;
	if (!dir && !ep->reply.found)
		rc = -ESTALE;
	else {
		generic_fillattr(idmap, mask, inode, stat);
		if (!dir) {
			stat->size = ep->reply.size;
			stat->nlink = ep->reply.links;
		}
	}
	tqv_done(ep);
	return rc;
}

static int tqv_open_inode(struct inode *inode, struct file *file)
{
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;
	int rc;

	if ((file->f_mode & FMODE_WRITE) || (file->f_flags & O_DIRECT))
		return -EOPNOTSUPP;
	rc = tqv_request(ep, TQV_INODE, inode->i_ino, 0, 0, NULL, NULL);
	if (rc)
		return rc;
	if (!ep->reply.found)
		rc = -ESTALE;
	tqv_done(ep);
	return rc;
}

static ssize_t tqv_read(struct kiocb *iocb, struct iov_iter *to)
{
	struct inode *inode = file_inode(iocb->ki_filp);
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;
	u32 n = min_t(size_t, iov_iter_count(to), TIDEFS_VFS_QUORUM_PAYLOAD);
	ssize_t done;
	int rc;

	if (iocb->ki_flags & IOCB_NOWAIT)
		return -EAGAIN;
	if (!n)
		return 0;
	if (iocb->ki_pos < 0)
		return -EINVAL;
	/* Fault before admission, never while stop waits for the gate. If a
	 * concurrent unmap races the nofault copy it receives normal short I/O. */
	if (fault_in_iov_iter_writeable(to, n) == n)
		return -EFAULT;
	rc = tqv_request(ep, TQV_READ, inode->i_ino, iocb->ki_pos, n, NULL, NULL);
	if (rc)
		return rc;
	if (!ep->reply.found) {
		done = -ESTALE;
	} else {
		pagefault_disable();
		done = copy_to_iter(ep->reply.data, ep->reply.bytes, to);
		pagefault_enable();
		if (!done && ep->reply.bytes)
			done = -EFAULT;
		if (done > 0)
			iocb->ki_pos += done;
	}
	tqv_done(ep);
	return done;
}

static bool tqv_valid_directory(const struct tqv_directory *dir)
{
	const u8 *prev = NULL;
	unsigned int prior_len = 0;
	u32 i;

	for (i = 0; i < dir->rows; ++i) {
		const u8 *row = dir->data + i * TQV_NAME_ROW;
		const u8 *name = row + 8;
		unsigned int len = get_unaligned_le16(row);
		u64 ino = get_unaligned_le64(row + 264);

		if (ino <= 1 || ino > ULONG_MAX || !len || len > NAME_MAX ||
		    memchr_inv(row + 2, 0, 6) || memchr_inv(name + len, 0, 256 - len) ||
		    memchr(name, 0, len) || memchr(name, '/', len) ||
		    (name[0] == '.' && (len == 1 || (len == 2 && name[1] == '.'))))
			return false;
		if (prev) {
			int order = memcmp(prev, name, min(prior_len, len));

			if (order > 0 || (!order && prior_len >= len))
				return false;
		}
		prev = name;
		prior_len = len;
	}
	return true;
}

static int tqv_open_directory(struct inode *inode, struct file *file)
{
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;
	struct tqv_directory *dir;
	int rc = -EMFILE;

	if ((file->f_mode & FMODE_WRITE) || (file->f_flags & O_DIRECT))
		return -EOPNOTSUPP;
	if (!atomic_add_unless(&ep->directories, 1, TQV_DIRECTORY_HANDLES))
		return -EMFILE;
	if (!atomic_add_unless(&tqv_node_directories, 1, TQV_NODE_DIRECTORY_HANDLES))
		goto uncharge_mount;
	dir = kmalloc(sizeof(*dir), GFP_KERNEL_ACCOUNT);
	if (!dir) {
		rc = -ENOMEM;
		goto uncharge_node;
	}
	rc = tqv_request(ep, TQV_DIRECTORY, 0, 0, 0, NULL, NULL);
	if (rc)
		goto free_dir;
	dir->rows = ep->reply.bytes / TQV_NAME_ROW;
	memcpy(dir->data, ep->reply.data, ep->reply.bytes);
	if (tqv_valid_directory(dir))
		file->private_data = dir;
	else
		rc = -EIO;
	tqv_done(ep);
	if (!rc)
		return 0;
free_dir:
	kfree(dir);
uncharge_node:
	atomic_dec(&tqv_node_directories);
uncharge_mount:
	atomic_dec(&ep->directories);
	return rc;
}

static int tqv_release_directory(struct inode *inode, struct file *file)
{
	struct tqv_endpoint *ep = inode->i_sb->s_fs_info;

	kfree(file->private_data);
	atomic_dec(&tqv_node_directories);
	atomic_dec(&ep->directories);
	return 0;
}

static int tqv_iterate(struct file *file, struct dir_context *ctx)
{
	struct tqv_endpoint *ep = file_inode(file)->i_sb->s_fs_info;
	const struct tqv_directory *dir = file->private_data;
	int rc;

	/* Legacy and in-kernel actors do not own a prepared syscall output. */
	if (!dirent64_prepared(ctx))
		return -EOPNOTSUPP;
	if (READ_ONCE(ep->stopped))
		return -ESHUTDOWN;
	if (ctx->pos < 0 || ctx->pos > dir->rows + 2)
		return -EINVAL;
	if (dir_emit_dots(file, ctx)) {
		while (ctx->pos < dir->rows + 2) {
			const u8 *row = dir->data + (ctx->pos - 2) * TQV_NAME_ROW;

			if (!dir_emit(ctx, row + 8, get_unaligned_le16(row),
				      get_unaligned_le64(row + 264), DT_REG))
				break;
			++ctx->pos;
		}
	}
	/* Preparation can block on user faults, but owns no endpoint locks.
	 * The old capture supplies bytes, never permission to copy them. */
	rc = dirent64_prepare_user(ctx);
	if (rc)
		return rc;
	rc = tqv_request(ep, TQV_BARRIER, 0, 0, 0, NULL, NULL);
	if (rc)
		return rc;
	rc = dirent64_publish(file, ctx);
	tqv_done(ep);
	return rc;
}

static int tqv_rename(struct mnt_idmap *idmap, struct inode *from_dir, struct dentry *from,
		      struct inode *to_dir, struct dentry *to, unsigned int flags)
{
	struct tqv_endpoint *ep = from_dir->i_sb->s_fs_info;
	int rc;

	if (flags || from_dir != to_dir || d_inode(to))
		return -EOPNOTSUPP;
	if (from->d_name.len > NAME_MAX || to->d_name.len > NAME_MAX)
		return -ENAMETOOLONG;
	rc = tqv_request(ep, TQV_RENAME, d_inode(from)->i_ino, 0, 0,
			 &from->d_name, &to->d_name);
	if (rc)
		return rc;
	/* Authority to complete is consumed here. VFS d_move is bookkeeping;
	 * neither resulting dentry can serve after stop without revalidation. */
	tqv_done(ep);
	return 0;
}

static int tqv_sync(struct super_block *sb, int wait)
{
	struct tqv_endpoint *ep = sb->s_fs_info;
	int rc;

	if (!wait)
		return 0; /* no dirty pages or deferred edits */
	rc = tqv_request(ep, TQV_BARRIER, 0, 0, 0, NULL, NULL);
	if (!rc)
		tqv_done(ep);
	return rc;
}

static int tqv_fsync(struct file *file, loff_t start, loff_t end, int data_only)
{
	return tqv_sync(file_inode(file)->i_sb, 1);
}

static int tqv_no_setattr(struct mnt_idmap *idmap, struct dentry *dentry, struct iattr *attrs)
{
	return -EOPNOTSUPP;
}

static int tqv_no_lock(struct file *file, int cmd, struct file_lock *lock)
{
	return -EOPNOTSUPP;
}

static const struct inode_operations tqv_dir_iops = {
	.lookup = tqv_lookup, .permission = tqv_permission, .getattr = tqv_getattr,
	.rename = tqv_rename, .setattr = tqv_no_setattr,
};
static const struct inode_operations tqv_file_iops = {
	.permission = tqv_permission, .getattr = tqv_getattr, .setattr = tqv_no_setattr,
};
static const struct file_operations tqv_dir_fops = {
	.fop_flags = FOP_PREPARED_DIRENTS,
	.open = tqv_open_directory, .release = tqv_release_directory,
	.iterate_shared = tqv_iterate, .llseek = default_llseek, .fsync = tqv_fsync,
	.lock = tqv_no_lock, .flock = tqv_no_lock,
};
static const struct file_operations tqv_file_fops = {
	.open = tqv_open_inode, .read_iter = tqv_read, .fsync = tqv_fsync,
	.lock = tqv_no_lock, .flock = tqv_no_lock,
};
static const struct super_operations tqv_sops = { .sync_fs = tqv_sync };

static int tqv_fill(struct super_block *sb, struct fs_context *fc)
{
	struct tqv_endpoint *ep = sb->s_fs_info;
	struct inode *inode;
	struct dentry *root;
	int rc;

	sb->s_op = &tqv_sops;
	sb->s_magic = 0x54495156; /* TIQV */
	sb->s_maxbytes = U32_MAX;
	sb->s_flags |= SB_NOATIME;
	set_default_d_op(sb, &tqv_dops);
	inode = tqv_inode(sb, 1, S_IFDIR | 0700);
	if (!inode)
		return -ENOMEM;
	root = d_make_root(inode);
	if (!root)
		return -ENOMEM;
	rc = tqv_request(ep, TQV_BARRIER, 0, 0, 0, NULL, NULL);
	if (rc) {
		dput(root);
		return rc;
	}
	sb->s_root = root;
	tqv_done(ep);
	return 0;
}

int tqv_get_tree(struct fs_context *fc, struct file *control)
{
	struct tqv_endpoint *ep;
	int rc;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	if (control->f_op != &tqv_controller || fc->source || (fc->sb_flags & SB_RDONLY))
		return -EINVAL;
	ep = control->private_data;
	mutex_lock(&ep->gate);
	if (ep->used || ep->stopped || !ep->identity.grant) {
		mutex_unlock(&ep->gate);
		return -EACCES;
	}
	ep->used = true;
	ep->attached = true;
	kref_get(&ep->refs);
	mutex_unlock(&ep->gate);
	fc->s_fs_info = ep;
	rc = get_tree_nodev(fc, tqv_fill);
	/* If Linux never transferred fc->s_fs_info to a superblock, this
	 * path still owes a positive stop and detach. Otherwise kill owns it. */
	if (fc->s_fs_info) {
		fc->s_fs_info = NULL;
		mutex_lock(&ep->gate);
		tqv_stop_locked(ep);
		ep->attached = false;
		mutex_unlock(&ep->gate);
		kref_put(&ep->refs, tqv_free);
	}
	return rc;
}

bool tqv_super(const struct super_block *sb)
{
	return sb->s_op == &tqv_sops;
}

void tqv_kill(struct super_block *sb)
{
	struct tqv_endpoint *ep = sb->s_fs_info;

	mutex_lock(&ep->gate);
	tqv_stop_locked(ep);
	mutex_unlock(&ep->gate);
	kill_anon_super(sb);
	mutex_lock(&ep->gate);
	ep->attached = false;
	mutex_unlock(&ep->gate);
	kref_put(&ep->refs, tqv_free);
}

int tqv_register(void)
{
	return misc_register(&tqv_control);
}

void tqv_unregister(void)
{
	misc_deregister(&tqv_control);
}
