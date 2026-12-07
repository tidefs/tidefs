/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Compile-only comparison between the reply model and Linux UAPI. */
#include <linux/fuse.h>
#include <stddef.h>
_Static_assert(FUSE_GETATTR == 3 && FUSE_ROOT_ID == 1, "GETATTR opcode and root id");
_Static_assert(sizeof(struct fuse_getattr_in) == 16 && offsetof(struct fuse_getattr_in, getattr_flags) == 0, "input");
_Static_assert(FUSE_GETATTR_FH == 1 && offsetof(struct fuse_getattr_in, fh) == 8 && sizeof(((struct fuse_getattr_in *)0)->fh) == 8, "handle target");
_Static_assert(sizeof(struct fuse_attr_out) == 104 && offsetof(struct fuse_attr_out, attr) == 16, "attribute reply");
#define FIELD(name, off, len) _Static_assert(offsetof(struct fuse_attr_out, attr) + offsetof(struct fuse_attr, name) == off && sizeof(((struct fuse_attr *)0)->name) == len, #name)
FIELD(ino,16,8); FIELD(mode,76,4); FIELD(nlink,80,4); FIELD(uid,84,4); FIELD(gid,88,4); FIELD(blksize,96,4);
/* The regular-file encoder is shared with entry_out, relative to fuse_attr. */
_Static_assert(sizeof(struct fuse_attr) == 88, "common attr");
_Static_assert(sizeof(struct fuse_entry_out) == 128 && offsetof(struct fuse_entry_out, attr) == 40, "entry attr offset");
FIELD(size,24,8); FIELD(blocks,32,8);

_Static_assert(FUSE_GETXATTR == 22, "getxattr opcode");
_Static_assert(FUSE_LISTXATTR == 23 && sizeof(struct fuse_getxattr_in) == 8, "listxattr input");
_Static_assert(offsetof(struct fuse_getxattr_in, size) == 0 && offsetof(struct fuse_getxattr_in, padding) == 4, "listxattr fields");
_Static_assert(sizeof(struct fuse_getxattr_out) == 8 && offsetof(struct fuse_getxattr_out, size) == 0, "listxattr size reply");

_Static_assert(FUSE_STATFS == 17 && sizeof(struct fuse_statfs_out) == 80, "statfs body");
_Static_assert(offsetof(struct fuse_statfs_out, st) == 0, "statfs wrapper");
#define SPACE_FIELD(f, pos, len) _Static_assert(offsetof(struct fuse_kstatfs, f) == pos && sizeof(((struct fuse_kstatfs *)0)->f) == len, #f)
SPACE_FIELD(blocks,0,8); SPACE_FIELD(bfree,8,8); SPACE_FIELD(bavail,16,8);
SPACE_FIELD(files,24,8); SPACE_FIELD(ffree,32,8); SPACE_FIELD(bsize,40,4);
SPACE_FIELD(namelen,44,4); SPACE_FIELD(frsize,48,4);

_Static_assert(FUSE_OPENDIR == 27 && FUSE_READDIR == 28 && FUSE_RELEASEDIR == 29, "directory opcodes");
_Static_assert(offsetof(struct fuse_dirent, ino) == 0 && offsetof(struct fuse_dirent, off) == 8, "directory cookies");
_Static_assert(offsetof(struct fuse_dirent, namelen) == 16 && offsetof(struct fuse_dirent, type) == 20 && offsetof(struct fuse_dirent, name) == 24, "directory record");
_Static_assert(FUSE_DIRENT_ALIGN(25) == 32 && FUSE_DIRENT_ALIGN(32) == 32, "directory record alignment");

_Static_assert(FUSE_FSYNCDIR == 30 && sizeof(struct fuse_fsync_in) == 16, "directory sync uses the file sync payload");
