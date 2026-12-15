/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_VFS_QUORUM_ENDPOINT_H
#define TIDEFS_VFS_QUORUM_ENDPOINT_H
#include <linux/ioctl.h>
#include <linux/types.h>

/* Private holder ABI: one flat-root request, no FUSE or member addresses.
 * Sized to carry one complete canonical payload, not a Linux page vector.
 */
#define TIDEFS_VFS_QUORUM_BYTES 4096
#define TIDEFS_VFS_QUORUM_PAYLOAD (TIDEFS_VFS_QUORUM_BYTES - 64)
struct tqv_arm {
	__u8 pool[16], dataset[16], holder[16], root[32];
	__u64 grant, incarnation, applied;
};
struct tqv_message {
	__u64 incarnation, ticket, inode, offset;
	__u32 operation, count, bytes, status;
	__u64 found;
	__u32 size, links;
	__u8 data[TIDEFS_VFS_QUORUM_BYTES];
};
enum tqv_operation {
	TQV_BARRIER = 1, TQV_LOOKUP, TQV_INODE, TQV_READ, TQV_RENAME, TQV_DIRECTORY,
};
#define TQV_ARM _IOW(0x7f, 0x41, struct tqv_arm)
#define TQV_TAKE _IOR(0x7f, 0x42, struct tqv_message)
#define TQV_STAGE _IOW(0x7f, 0x43, struct tqv_message)
#define TQV_PUBLISH _IO(0x7f, 0x44)
#define TQV_STOP _IO(0x7f, 0x45)
#define TQV_DRAIN _IO(0x7f, 0x46)

#ifdef __KERNEL__
struct file;
struct fs_context;
struct super_block;
int tqv_register(void);
void tqv_unregister(void);
int tqv_get_tree(struct fs_context *fc, struct file *control);
bool tqv_super(const struct super_block *sb);
void tqv_kill(struct super_block *sb);
#endif
#endif
