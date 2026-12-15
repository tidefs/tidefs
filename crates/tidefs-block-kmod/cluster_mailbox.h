/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_CLUSTER_MAILBOX_H
#define TIDEFS_CLUSTER_MAILBOX_H
#include <linux/ioctl.h>
#include <linux/types.h>

#define TIDEFS_CLUSTER_BYTES 4096
/* Private fixed-width experiment, not a UAPI stability promise. Control:
 * ARM before exposing the disk, TAKE returns -EAGAIN when idle, PUT stages
 * a decision, STOP serializes against successful completion, DRAIN checks
 * local retirement. Only the authenticated holder may own the control fd.
 */
struct tidefs_cluster_arm {
	__u8 pool[16];
	__u8 volume[16];
	__u64 grant;
	__u64 lifetime;
	__u64 capacity;
};
struct tidefs_cluster_io {
	__u64 lifetime;
	__u64 seq;
	__u64 offset;
	__u32 kind;
	__u32 len;
	__u32 status;
	__u32 pad;
	__u8 body[TIDEFS_CLUSTER_BYTES];
};
enum tidefs_cluster_kind { TIDEFS_CLUSTER_READ = 1, TIDEFS_CLUSTER_WRITE, TIDEFS_CLUSTER_FLUSH };
#define TIDEFS_CLUSTER_ARM _IOW(0x7f, 0x31, struct tidefs_cluster_arm)
#define TIDEFS_CLUSTER_TAKE _IOR(0x7f, 0x32, struct tidefs_cluster_io)
#define TIDEFS_CLUSTER_PUT _IOW(0x7f, 0x33, struct tidefs_cluster_io)
#define TIDEFS_CLUSTER_STOP _IO(0x7f, 0x34)
#define TIDEFS_CLUSTER_DRAIN _IO(0x7f, 0x35)
/* Sequence is the scalar ioctl argument on the 64-bit holder ABI. */
#define TIDEFS_CLUSTER_PUBLISH _IO(0x7f, 0x36)
#ifdef __KERNEL__
#include <linux/blkdev.h>
struct gendisk;
struct request;
struct tidefs_rw_disk;
bool tidefs_cluster_requested(void);
int tidefs_cluster_register(void);
void tidefs_cluster_unregister(void);
struct tidefs_rw_disk *tidefs_cluster_disk_add(u64 capacity);
void tidefs_rw_disk_del(struct tidefs_rw_disk *rw);
bool tidefs_copy(struct request *rq, u8 *buf, bool gather);
void tidefs_cluster_request(struct request *rq);
int tidefs_cluster_open(struct gendisk *disk, blk_mode_t mode);
void tidefs_cluster_release(struct gendisk *disk);
#endif
#endif
