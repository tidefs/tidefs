/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Lower-file custody and an ordered process-context blk-mq worker. No format
 * or publication decisions occur here. Reclaim must not recurse through
 * block I/O while the native controller is publishing to the lower fs.
 */
#include <linux/blk-mq.h>
#include <linux/capability.h>
#include <linux/cred.h>
#include <linux/file.h>
#include <linux/filelock.h>
#include <linux/highmem.h>
#include <linux/ioctl.h>
#include <linux/magic.h>
#include <linux/module.h>
#include <linux/sched/mm.h>
#include <linux/slab.h>
#include <linux/workqueue.h>
#include "cluster_mailbox.h"

#define TIDEFS_SECTOR 4096
#define TIDEFS_READ_LIMIT (128 * 1024)
/* Private, no-pointer native admin command, also used by tidefsctl. */
#define TIDEFS_IOC_CHECKPOINT _IO(0x7f, 0x22)

static bool canonical_writable;
module_param(canonical_writable, bool, 0400);
MODULE_PARM_DESC(canonical_writable, "Require a clean single-member append-only writable takeover (private ext4 backing)");

struct tidefs_rw_disk {
	struct blk_mq_tag_set tags;
	struct gendisk *disk;
	struct workqueue_struct *workqueue;
	void *state;
	bool read_only;
	bool ordinary;
	bool clustered;
	u8 *read_staging;
	u8 buffer[TIDEFS_SECTOR];
};

struct tidefs_rw_request {
	struct work_struct work;
};

struct tidefs_rw_admission {
	struct work_struct work;
	const struct cred *cred;
	void (*run)(void *);
	void *state;
};

void tidefs_member_admit(struct file *file, void *state, void (*run)(void *));
bool tidefs_rw_requested(void);
struct file *tidefs_rw_open(unsigned int fd);
void tidefs_rw_release(struct file *file);
int tidefs_rw_sync(struct file *file);
int tidefs_rw_transfer(struct file *file, u64 offset, u8 *bytes, size_t count, bool write);
struct tidefs_rw_disk *tidefs_rw_disk_add(void *state, u64 capacity);
struct tidefs_rw_disk *tidefs_ordinary_disk_add(void *state, u64 capacity, u32 physical, bool write, bool clean_read_only);
void tidefs_rw_disk_del(struct tidefs_rw_disk *rw);
int tidefs_ordinary_operate(void *state, unsigned int op, u64 offset, u8 *bytes);
int tidefs_ordinary_stage_read(const void *state, u64 offset, u8 *bytes, size_t count);
int tidefs_rw_operate(void *state, unsigned int op, u64 offset, u8 *bytes);

bool tidefs_rw_requested(void)
{
	return canonical_writable;
}

static int tidefs_rw_flock(struct file *file, unsigned char type)
{
	struct file_lock *lock;
	int err;

	lock = locks_alloc_lock();
	if (!lock)
		return -ENOMEM;
	lock->c.flc_flags = FL_FLOCK;
	lock->c.flc_type = type;
	lock->c.flc_owner = file;
	lock->c.flc_file = file;
	lock->c.flc_pid = task_tgid_nr(current);
	lock->fl_end = OFFSET_MAX;
	err = locks_lock_file_wait(file, lock);
	locks_free_lock(lock);
	return err;
}

struct file *tidefs_rw_open(unsigned int fd)
{
	struct file *probe, *file;
	struct inode *inode;
	int err;

	if (!capable(CAP_SYS_ADMIN))
		return ERR_PTR(-EPERM);
	probe = fget(fd);
	if (!probe)
		return ERR_PTR(-EBADF);
	inode = file_inode(probe);
	if ((probe->f_mode & (FMODE_READ | FMODE_WRITE)) != FMODE_READ ||
	    !S_ISREG(inode->i_mode) || probe->f_mapping != inode->i_mapping ||
	    inode->i_sb->s_magic != EXT4_SUPER_MAGIC ||
	    !uid_eq(inode->i_uid, GLOBAL_ROOT_UID) || (inode->i_mode & 0077) ||
	    IS_SWAPFILE(inode)) {
		file = ERR_PTR(-EOPNOTSUPP);
		goto drop_probe;
	}
	err = inode_permission(mnt_idmap(probe->f_path.mnt), inode,
			       MAY_OPEN | MAY_READ | MAY_WRITE);
	if (err) {
		file = ERR_PTR(err);
		goto drop_probe;
	}
	/* A fresh file description holds the flock. Closing or unlocking the
	 * caller's descriptor (or any dup of it) cannot release our grant.
	 * Opening O_RDWR also conflicts with the native read-only inode pin.
	 */
	file = dentry_open(&probe->f_path, O_RDWR | O_LARGEFILE, current_cred());
	if (IS_ERR(file))
		goto drop_probe;
	if (file->f_op->flock) {
		err = -EOPNOTSUPP;
		goto fail_file;
	}
	err = tidefs_rw_flock(file, F_WRLCK);
	if (err)
		goto fail_file;
	goto drop_probe;
fail_file:
	fput(file);
	file = ERR_PTR(err == -EAGAIN ? -EBUSY : err);
drop_probe:
	fput(probe);
	return file;
}

static void tidefs_member_admit_work(struct work_struct *work)
{
	struct tidefs_rw_admission *job = container_of(work, struct tidefs_rw_admission, work);
	const struct cred *old = override_creds(job->cred);

	job->run(job->state);
	revert_creds(old);
}

/* The caller checks privilege and claims the lower file before any work
 * is queued. Use a fresh task stack for graph walks and lower I/O. Join
 * before returning the caller's state and dropping this extra reference on
 * the calling task, where a last fput can release a failed canonical claim.
 */
void tidefs_member_admit(struct file *file, void *state, void (*run)(void *))
{
	struct tidefs_rw_admission job = {
		.cred = get_current_cred(),
		.run = run,
		.state = state,
	};

	get_file(file);
	INIT_WORK_ONSTACK(&job.work, tidefs_member_admit_work);
	schedule_work(&job.work);
	flush_work(&job.work);
	destroy_work_on_stack(&job.work);
	put_cred(job.cred);
	fput(file);
}

void tidefs_rw_release(struct file *file)
{
	/* fput releases the flock and O_RDWR reference together. */
	fput(file);
}

int tidefs_rw_sync(struct file *file)
{
	/* Flush member bytes and their retrieval metadata, not incidental
	 * inode timestamps. This is still a full-file persistence barrier:
	 * the lower filesystem must commit newly allocated extents, report
	 * writeback errors and honor the backing device's cache ordering.
	 */
	return vfs_fsync(file, 1);
}

int tidefs_rw_transfer(struct file *file, u64 offset, u8 *bytes, size_t count, bool write)
{
	loff_t pos = offset;
	ssize_t n;

	if (!count || count > MAX_RW_COUNT || count % TIDEFS_SECTOR ||
	    offset % TIDEFS_SECTOR || offset > S64_MAX - count ||
	    pos + count > i_size_read(file_inode(file)))
		return -EIO;
	n = write ? kernel_write(file, bytes, count, &pos) :
		    kernel_read(file, bytes, count, &pos);
	return n == count ? 0 : (n < 0 ? n : -EIO);
}

bool tidefs_copy(struct request *rq, u8 *buf, bool gather)
{
	struct req_iterator it;
	struct bio_vec bv;
	unsigned int done = 0;

	rq_for_each_segment(bv, rq, it) {
		void *data;

		if (bv.bv_len > TIDEFS_SECTOR - done)
			return false;
		data = kmap_local_page(bv.bv_page);
		if (gather)
			memcpy(buf + done, data + bv.bv_offset, bv.bv_len);
		else
			memcpy(data + bv.bv_offset, buf + done, bv.bv_len);
		kunmap_local(data);
		done += bv.bv_len;
	}
	return done == TIDEFS_SECTOR;
}

static int tidefs_range_read(struct tidefs_rw_disk *rw, struct request *rq,
			     u64 offset, unsigned int bytes)
{
	struct req_iterator it;
	struct bio_vec bv;
	unsigned int done = 0;
	int err;

	if (!bytes || bytes > TIDEFS_READ_LIMIT || bytes % TIDEFS_SECTOR)
		return -EINVAL;
	/* Validate the whole destination before publishing even its first
	 * segment. The request belongs to this worker until completion.
	 */
	rq_for_each_segment(bv, rq, it) {
		if (bv.bv_len > bytes - done)
			return -EIO;
		done += bv.bv_len;
	}
	if (done != bytes)
		return -EIO;
	err = tidefs_ordinary_stage_read(rw->state, offset, rw->read_staging, bytes);
	if (err)
		return err;
	done = 0;
	rq_for_each_segment(bv, rq, it) {
		void *data = kmap_local_page(bv.bv_page);

		memcpy(data + bv.bv_offset, rw->read_staging + done, bv.bv_len);
		kunmap_local(data);
		done += bv.bv_len;
	}
	return 0;
}

static int tidefs_operate(struct tidefs_rw_disk *rw, unsigned int op, u64 offset)
{
	if (rw->ordinary)
		return tidefs_ordinary_operate(rw->state, op, offset, rw->buffer);
	return tidefs_rw_operate(rw->state, op, offset, rw->buffer);
}

static void tidefs_rw_run(struct work_struct *work)
{
	struct tidefs_rw_request *req = container_of(work, struct tidefs_rw_request, work);
	struct request *rq = blk_mq_rq_from_pdu(req);
	struct tidefs_rw_disk *rw = rq->q->queuedata;
	unsigned int noio = memalloc_noio_save();
	int err = -EOPNOTSUPP;

	if (rw->clustered) {
		memalloc_noio_restore(noio);
		tidefs_cluster_request(rq);
		return;
	}

	/* Ordered worker: lower FS I/O never runs in the submitter's bio chain.
	 * This is the only context that borrows the Rust state and sector buffer.
	 */
	if (rw->read_only) {
		sector_t sector = blk_rq_pos(rq);

		err = -EROFS;
		if (req_op(rq) != REQ_OP_READ ||
		    (rq->cmd_flags & (REQ_PREFLUSH | REQ_FUA)))
			goto done;
		err = -EINVAL;
		if (sector > U64_MAX / 512)
			goto done;
		if (rw->read_staging) {
			err = tidefs_range_read(rw, rq, sector * 512, blk_rq_bytes(rq));
			goto done;
		}
		if (blk_rq_bytes(rq) != TIDEFS_SECTOR)
			goto done;
		err = tidefs_operate(rw, 0, sector * 512);
		if (!err && !tidefs_copy(rq, rw->buffer, false))
			err = -EIO;
	} else if (req_op(rq) == REQ_OP_FLUSH) {
		err = tidefs_operate(rw, 2, 0);
	} else if (blk_rq_bytes(rq) == TIDEFS_SECTOR &&
		   (req_op(rq) == REQ_OP_READ || req_op(rq) == REQ_OP_WRITE)) {
		bool write = req_op(rq) == REQ_OP_WRITE;
		sector_t sector = blk_rq_pos(rq);

		if (sector > U64_MAX / 512) {
			err = -EINVAL;
			goto done;
		}
		if (rq->cmd_flags & REQ_PREFLUSH) {
			err = tidefs_operate(rw, 2, 0);
			if (err)
				goto done;
		}
		if (write && !tidefs_copy(rq, rw->buffer, true)) {
			err = -EIO;
			goto done;
		}
		/* Every acknowledged write is stable, including requests with FUA. */
		err = tidefs_operate(rw, write, sector * 512);
		if (!err && !write && !tidefs_copy(rq, rw->buffer, false))
			err = -EIO;
	}
done:
	memalloc_noio_restore(noio);
	blk_mq_end_request(rq, errno_to_blk_status(err));
}

static int tidefs_rw_init_req(struct blk_mq_tag_set *set, struct request *rq,
			     unsigned int hctx_idx, int node)
{
	struct tidefs_rw_request *pdu = blk_mq_rq_to_pdu(rq);

	INIT_WORK(&pdu->work, tidefs_rw_run);
	return 0;
}

static blk_status_t tidefs_rw_queue(struct blk_mq_hw_ctx *hctx,
				    const struct blk_mq_queue_data *bd)
{
	struct tidefs_rw_disk *rw = hctx->queue->queuedata;
	struct tidefs_rw_request *pdu = blk_mq_rq_to_pdu(bd->rq);

	/* One live dispatch per request. A completed tag can be reused while
	 * its callback returns; Linux workqueues serialize that same work item.
	 */
	blk_mq_start_request(bd->rq);
	WARN_ON_ONCE(!queue_work(rw->workqueue, &pdu->work));
	return BLK_STS_OK;
}

struct tidefs_checkpoint_job {
	struct work_struct work;
	struct tidefs_rw_disk *rw;
	int result;
};

static void tidefs_checkpoint_run(struct work_struct *work)
{
	struct tidefs_checkpoint_job *job = container_of(work, struct tidefs_checkpoint_job, work);
	unsigned int noio = memalloc_noio_save();

	job->result = tidefs_operate(job->rw, 3, 0);
	memalloc_noio_restore(noio);
}

static int tidefs_rw_ioctl(struct block_device *bdev, blk_mode_t mode,
			   unsigned int cmd, unsigned long arg)
{
	struct tidefs_checkpoint_job job;

	if (cmd != TIDEFS_IOC_CHECKPOINT)
		return -ENOTTY;
	if (arg)
		return -EINVAL;
	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	if (!(mode & BLK_OPEN_WRITE))
		return -EBADF;
	if (!(mode & BLK_OPEN_EXCL))
		return -EBUSY;

	/* The open bdev pins the module. The same ordered worker exclusively
	 * borrows the writer and buffer for block I/O and admin checkpoints.
	 * The caller quiesces I/O; exclusive open is not a raw-writer fence.
	 */
	job.rw = bdev->bd_disk->queue->queuedata;
	INIT_WORK_ONSTACK(&job.work, tidefs_checkpoint_run);
	queue_work(job.rw->workqueue, &job.work);
	flush_work(&job.work);
	destroy_work_on_stack(&job.work);
	return job.result;
}

static const struct block_device_operations tidefs_rw_fops = {
	.owner = THIS_MODULE,
	.ioctl = tidefs_rw_ioctl,
#ifdef CONFIG_COMPAT
	.compat_ioctl = tidefs_rw_ioctl,
#endif
};
static int tidefs_ro_open(struct gendisk *disk, blk_mode_t mode)
{
	return (mode & BLK_OPEN_WRITE) ? -EROFS : 0;
}

static int tidefs_ro_set(struct block_device *bdev, bool ro)
{
	return ro ? 0 : -EROFS;
}

static const struct block_device_operations tidefs_ro_fops = {
	.owner = THIS_MODULE,
	.open = tidefs_ro_open,
	.set_read_only = tidefs_ro_set,
};

static const struct block_device_operations tidefs_cluster_fops = {
	.owner = THIS_MODULE,
	.open = tidefs_cluster_open,
	.release = tidefs_cluster_release,
};

static const struct blk_mq_ops tidefs_rw_mq_ops = {
	.queue_rq = tidefs_rw_queue,
	.init_request = tidefs_rw_init_req,
};

static struct tidefs_rw_disk *tidefs_disk_add(void *state, u64 capacity,
					    u32 physical, bool read_only, bool ordinary, bool clustered,
					    bool clean_read_only)
{
	struct queue_limits limits = {
		.logical_block_size = TIDEFS_SECTOR,
		.physical_block_size = physical,
		.max_hw_sectors = (clean_read_only ? TIDEFS_READ_LIMIT : TIDEFS_SECTOR) / 512,
		.features = read_only ? 0 : BLK_FEAT_WRITE_CACHE | BLK_FEAT_FUA,
	};
	struct tidefs_rw_disk *rw;
	int err;

	rw = kzalloc(sizeof(*rw), GFP_KERNEL);
	if (!rw)
		return ERR_PTR(-ENOMEM);
	rw->state = state;
	rw->read_only = read_only;
	rw->ordinary = ordinary;
	rw->clustered = clustered;
	if (clean_read_only) {
		rw->read_staging = kvzalloc(TIDEFS_READ_LIMIT, GFP_KERNEL);
		if (!rw->read_staging) {
			err = -ENOMEM;
			goto alloc_failed;
		}
	}
	rw->workqueue = alloc_ordered_workqueue(clustered ? "tidefs-cluster" :
					       ordinary ? "tidefs-ordinary" : "tidefs-canonical",
					       clustered ? 0 : WQ_MEM_RECLAIM);
	if (!rw->workqueue) {
		err = -ENOMEM;
		goto alloc_failed;
	}
	rw->tags.ops = &tidefs_rw_mq_ops;
	rw->tags.nr_hw_queues = 1;
	rw->tags.queue_depth = clustered ? 1 : 16;
	rw->tags.numa_node = NUMA_NO_NODE;
	rw->tags.flags = BLK_MQ_F_NO_SCHED_BY_DEFAULT;
	rw->tags.cmd_size = sizeof(struct tidefs_rw_request);
	err = blk_mq_alloc_tag_set(&rw->tags);
	if (err)
		goto clean_worker;
	rw->disk = blk_mq_alloc_disk(&rw->tags, &limits, rw);
	if (IS_ERR(rw->disk)) {
		err = PTR_ERR(rw->disk);
		goto clean_tags;
	}
	rw->disk->fops = clustered ? &tidefs_cluster_fops :
			read_only ? &tidefs_ro_fops : &tidefs_rw_fops;
	if (read_only)
		set_bit(GD_READ_ONLY, &rw->disk->state);
	rw->disk->flags |= GENHD_FL_NO_PART;
	if (clustered)
		rw->disk->flags |= GENHD_FL_DIRECT_ONLY;
	strscpy(rw->disk->disk_name, clustered ? "tidefs-cluster" : "tidefs");
	set_capacity(rw->disk, capacity / 512);
	err = add_disk(rw->disk);
	if (!err)
		return rw;
	put_disk(rw->disk);
clean_tags:
	blk_mq_free_tag_set(&rw->tags);
clean_worker:
	destroy_workqueue(rw->workqueue);
alloc_failed:
	kvfree(rw->read_staging);
	kfree(rw);
	return ERR_PTR(err);
}

struct tidefs_rw_disk *tidefs_rw_disk_add(void *state, u64 capacity)
{
	return tidefs_disk_add(state, capacity, TIDEFS_SECTOR, false, false, false, false);
}

struct tidefs_rw_disk *tidefs_ordinary_disk_add(void *state, u64 capacity, u32 physical, bool write, bool clean_read_only)
{
	return tidefs_disk_add(state, capacity, physical, !write, true, false, clean_read_only);
}

struct tidefs_rw_disk *tidefs_cluster_disk_add(u64 capacity)
{
	return tidefs_disk_add(NULL, capacity, TIDEFS_SECTOR, false, false, true, false);
}

void tidefs_rw_disk_del(struct tidefs_rw_disk *rw)
{
	del_gendisk(rw->disk);
	destroy_workqueue(rw->workqueue);
	put_disk(rw->disk);
	blk_mq_free_tag_set(&rw->tags);
	kvfree(rw->read_staging);
	kfree(rw);
}
