/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Private native disk rendezvous. No member, RPC, or grant decision lives
 * here. The kernel owns dispatch, the one pending slot and final completion.
 */
#include <linux/blk-mq.h>
#include <linux/capability.h>
#include <linux/fs.h>
#include <linux/jiffies.h>
#include <linux/miscdevice.h>
#include <linux/module.h>
#include <linux/mutex.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/uaccess.h>
#include <linux/wait.h>
#include "cluster_mailbox.h"

static bool cluster_mailbox_test;
module_param(cluster_mailbox_test, bool, 0400);
static DEFINE_MUTEX(control);
static DEFINE_MUTEX(gate);
static DECLARE_WAIT_QUEUE_HEAD(changed);
static struct tidefs_cluster_arm identity;
static struct tidefs_cluster_io pending;
static struct tidefs_rw_disk *disk;
static unsigned int openers;
static bool claimed, closed, ready, taken;
static struct request *live;
static u64 last_seq;

bool tidefs_cluster_requested(void)
{
	return cluster_mailbox_test;
}

/* The gate also covers the final copy and end_request. Never wait here. */
static void close_gate(void)
{
	lockdep_assert_held(&gate);
	WRITE_ONCE(closed, true);
	wake_up_all(&changed);
}

int tidefs_cluster_open(struct gendisk *unused, blk_mode_t mode)
{
	int err = -ENODEV;

	mutex_lock(&gate);
	if (!closed && openers != UINT_MAX) {
		openers++;
		err = 0;
	}
	mutex_unlock(&gate);
	return err;
}

void tidefs_cluster_release(struct gendisk *unused)
{
	mutex_lock(&gate);
	if (!WARN_ON_ONCE(!openers))
		openers--;
	mutex_unlock(&gate);
}

/* Validate the whole mapping before any read response touches pages. */
static bool exact_segments(struct request *rq)
{
	struct req_iterator it;
	struct bio_vec bv;
	unsigned int n = 0;

	rq_for_each_segment(bv, rq, it) {
		if (bv.bv_len > TIDEFS_CLUSTER_BYTES - n)
			return false;
		n += bv.bv_len;
	}
	return n == TIDEFS_CLUSTER_BYTES;
}

static void finish_request(blk_status_t status)
{
	struct request *rq = live;

	lockdep_assert_held(&gate);
	memzero_explicit(&pending, sizeof(pending));
	ready = false;
	WRITE_ONCE(live, NULL);
	blk_mq_end_request(rq, status);
	wake_up_all(&changed);
}

void tidefs_cluster_request(struct request *rq)
{
	u64 capacity = READ_ONCE(identity.capacity);
	u64 sector = blk_rq_pos(rq);
	unsigned int kind, len;

	if (req_op(rq) == REQ_OP_FLUSH) {
		kind = TIDEFS_CLUSTER_FLUSH;
		len = 0;
		sector = 0;
		if (blk_rq_bytes(rq))
			goto refuse;
	} else {
		if (req_op(rq) == REQ_OP_READ)
			kind = TIDEFS_CLUSTER_READ;
		else if (req_op(rq) == REQ_OP_WRITE)
			kind = TIDEFS_CLUSTER_WRITE;
		else
			goto refuse;
		len = TIDEFS_CLUSTER_BYTES;
		if (blk_rq_bytes(rq) != len || !exact_segments(rq) || sector % (len / 512) ||
		    capacity < len || sector > (capacity - len) / 512 ||
		    (rq->cmd_flags & REQ_PREFLUSH) ||
		    (kind == TIDEFS_CLUSTER_READ && (rq->cmd_flags & REQ_FUA)))
			goto refuse;
	}

	mutex_lock(&gate);
	if (closed)
		goto end;
	if (WARN_ON_ONCE(live) || last_seq == U64_MAX) {
		close_gate();
		goto end;
	}
	memset(&pending, 0, sizeof(pending));
	pending.lifetime = identity.lifetime;
	pending.seq = ++last_seq;
	pending.offset = sector * 512;
	pending.kind = kind;
	pending.len = len;
	if (kind == TIDEFS_CLUSTER_WRITE && !tidefs_copy(rq, pending.body, true)) {
		close_gate();
		goto end;
	}
	WRITE_ONCE(live, rq);
	taken = false;
	ready = false;
	wake_up_all(&changed);
	mutex_unlock(&gate);
	/* Only this ordered worker can create a new live slot. After successful
	 * publication do not touch rq, even if its tag has already been reused. */
	wait_event_timeout(changed, READ_ONCE(closed) || !READ_ONCE(live), 20 * HZ);
	mutex_lock(&gate);
	if (live) {
		close_gate();
		finish_request(BLK_STS_IOERR);
	}
	mutex_unlock(&gate);
	return;
end:
	blk_mq_end_request(rq, BLK_STS_IOERR);
	mutex_unlock(&gate);
	return;
refuse:
	blk_mq_end_request(rq, BLK_STS_NOTSUPP);
}

static int arm(unsigned long arg)
{
	struct tidefs_cluster_arm new;
	struct tidefs_rw_disk *added;

	if (copy_from_user(&new, (void __user *)arg, sizeof(new)))
		return -EFAULT;
	if (!new.lifetime || !new.grant || !new.capacity || new.capacity > S64_MAX ||
	    new.capacity % TIDEFS_CLUSTER_BYTES || !memchr_inv(new.pool, 0, sizeof(new.pool)) ||
	    !memchr_inv(new.volume, 0, sizeof(new.volume)))
		return -EINVAL;
	mutex_lock(&gate);
	if (closed || identity.lifetime) {
		mutex_unlock(&gate);
		return -EBUSY;
	}
	identity = new;
	mutex_unlock(&gate);
	/* Never hold the gate across add_disk or del_gendisk. */
	added = tidefs_cluster_disk_add(new.capacity);
	if (IS_ERR(added)) {
		mutex_lock(&gate);
		close_gate();
		mutex_unlock(&gate);
		return PTR_ERR(added);
	}
	disk = added;
	mutex_lock(&gate);
	/* A racing stop may have won while add_disk was in progress. The
	 * assigned disk still belongs to this stopped endpoint for DRAIN. */
	if (closed) {
		mutex_unlock(&gate);
		return -ESHUTDOWN;
	}
	mutex_unlock(&gate);
	return 0;
}

static int take(unsigned long arg)
{
	struct tidefs_cluster_io *wire;
	int err = 0;

	wire = kmalloc(sizeof(*wire), GFP_KERNEL);
	if (!wire)
		return -ENOMEM;
	mutex_lock(&gate);
	if (closed)
		err = -ESHUTDOWN;
	else if (!live || taken)
		err = -EAGAIN;
	else {
		*wire = pending;
		taken = true;
	}
	mutex_unlock(&gate);
	/* No user fault wait can hold the completion/stop lock. A lost copy
	 * closes the gate and must never make this command retrievable twice. */
	if (!err && copy_to_user((void __user *)arg, wire, sizeof(*wire))) {
		mutex_lock(&gate);
		close_gate();
		mutex_unlock(&gate);
		err = -EFAULT;
	}
	kfree_sensitive(wire);
	return err;
}

static int put(unsigned long arg)
{
	struct tidefs_cluster_io *wire;
	int err = 0;

	wire = memdup_user((void __user *)arg, sizeof(*wire));
	if (IS_ERR(wire))
		return PTR_ERR(wire);
	mutex_lock(&gate);
	if (closed)
		err = -ESHUTDOWN;
	else if (!live || !taken || ready || wire->lifetime != pending.lifetime ||
		 wire->seq != pending.seq || wire->kind != pending.kind ||
		 wire->offset != pending.offset || wire->len != pending.len ||
		 wire->status > 1 || wire->pad)
		err = -ESTALE;
	else {
		if (wire->status) {
			close_gate();
		} else {
			if (wire->kind == TIDEFS_CLUSTER_READ)
				memcpy(pending.body, wire->body, TIDEFS_CLUSTER_BYTES);
			ready = true;
		}
	}
	mutex_unlock(&gate);
	kfree_sensitive(wire);
	return err;
}

/* Called while the trusted holder still owns its recall lock. No user
 * memory, allocation or wait here. A contended gate returns to userspace
 * with no effect; the holder may reauthorize the same exact sequence. */
static int publish(unsigned long seq)
{
	int err = 0;

	if (!IS_ENABLED(CONFIG_64BIT))
		return -EOPNOTSUPP;
	if (!mutex_trylock(&gate))
		return -EAGAIN;
	if (closed)
		err = -ESHUTDOWN;
	else if (!live || !ready || seq != pending.seq)
		err = -ESTALE;
	else if (pending.kind == TIDEFS_CLUSTER_READ && !tidefs_copy(live, pending.body, false)) {
		close_gate();
		finish_request(BLK_STS_IOERR);
		err = -EIO;
	} else {
		finish_request(BLK_STS_OK);
	}
	mutex_unlock(&gate);
	return err;
}

static int drain(void)
{
	int err;

	mutex_lock(&gate);
	err = closed && !openers && disk ? 0 : -EBUSY;
	mutex_unlock(&gate);
	if (err)
		return err;
	/* The immutable stopped gate refuses new opens; disk deletion and
	 * destroy_workqueue join request ownership before reporting success. */
	tidefs_rw_disk_del(disk);
	disk = NULL;
	return 0;
}

static long mailbox_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	long err;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	/* STOP never waits for a data ioctl, a user page fault, or an RPC. */
	if (cmd == TIDEFS_CLUSTER_STOP) {
		mutex_lock(&gate);
		close_gate();
		mutex_unlock(&gate);
		return 0;
	}
	if (cmd == TIDEFS_CLUSTER_TAKE)
		return take(arg);
	if (cmd == TIDEFS_CLUSTER_PUT)
		return put(arg);
	if (cmd == TIDEFS_CLUSTER_PUBLISH)
		return publish(arg);
	mutex_lock(&control);
	switch (cmd) {
	case TIDEFS_CLUSTER_ARM:
		err = arm(arg);
		break;
	case TIDEFS_CLUSTER_DRAIN:
		err = drain();
		break;
	default:
		err = -ENOTTY;
	}
	mutex_unlock(&control);
	return err;
}

static __poll_t mailbox_poll(struct file *file, poll_table *wait)
{
	__poll_t events = 0;

	poll_wait(file, &changed, wait);
	mutex_lock(&gate);
	if (closed)
		events = EPOLLHUP;
	else if (live && !taken)
		events = EPOLLIN | EPOLLRDNORM;
	mutex_unlock(&gate);
	return events;
}

static int mailbox_open(struct inode *inode, struct file *file)
{
	int err = -EBUSY;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	mutex_lock(&gate);
	if (!claimed && !closed) {
		claimed = true;
		err = 0;
	}
	mutex_unlock(&gate);
	return err;
}

static int mailbox_release(struct inode *inode, struct file *file)
{
	mutex_lock(&gate);
	close_gate();
	mutex_unlock(&gate);
	/* Kernel scope remains stopped until unload; do not infer grant return. */
	return 0;
}

static const struct file_operations mailbox_ops = {
	.owner = THIS_MODULE,
	.open = mailbox_open,
	.release = mailbox_release,
	.unlocked_ioctl = mailbox_ioctl,
	.poll = mailbox_poll,
};
static struct miscdevice mailbox_device = {
	.minor = MISC_DYNAMIC_MINOR,
	.name = "tidefs-cluster-control",
	.fops = &mailbox_ops,
	.mode = 0600,
};

int tidefs_cluster_register(void)
{
	return misc_register(&mailbox_device);
}

void tidefs_cluster_unregister(void)
{
	misc_deregister(&mailbox_device);
	/* Module references exclude new control ioctls and open block files.
	 * As with DRAIN, free queue storage only after its worker has joined. */
	mutex_lock(&gate);
	close_gate();
	mutex_unlock(&gate);
	if (disk)
		tidefs_rw_disk_del(disk);
}
