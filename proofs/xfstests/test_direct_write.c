/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Compile the real write_iter and its direct path. Only kernel callbacks are
 * simulated. Record the lock state at the copy; do not generate a page fault. */
#include <assert.h>
#include <errno.h>
#include <limits.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>
typedef int64_t host_off;
#define loff_t host_off
typedef uint64_t u64;
typedef uint32_t u32;
struct tidefs_posix_vfs_mount { bool engine_backed; };
struct super { struct tidefs_posix_vfs_mount *s_fs_info; };
struct inode { struct super *i_sb; int i_ino, i_mapping; loff_t size; };
struct tidefs_posix_vfs_open_file_state { int fh_ino, fh_id; bool times_dirty; };
struct file { struct inode *inode; void *private_data; };
struct kiocb { struct file *ki_filp; loff_t ki_pos; int ki_flags; };
struct iov_iter { size_t used, len; };
#define file_inode(f) ((f)->inode)
#define iov_iter_count(v) ((v)->len - (v)->used)
#define iov_iter_revert(v,n) ((v)->used -= (n))
#define IOCB_DIRECT 1
#define max_t(t,a,b) ((t)(a) > (t)(b) ? (t)(a) : (t)(b))
#define min_t(t,a,b) ((t)(a) < (t)(b) ? (t)(a) : (t)(b))
#define i_size_read(i) ((i)->size)
#define i_size_write(i,n) ((i)->size = (n))
#define tidefs_posix_vfs_activate_engine(c) ((c)->engine_backed ? 0 : -EIO)
#define file_remove_privs(f) 0
#define file_update_time(f) 0
#define inode_set_mtime_to_ts(i,t) ((void)0)
#define mark_inode_dirty(i) ((void)0)
#define tidefs_posix_vfs_persist_inode_times_best_effort(i,f) ((void)0)
/* The fixed-table branch is compiled but not invoked. */
#define TIDEFS_KERNEL_POOL_FILE_DATA_SIZE 1
struct tidefs_posix_vfs_kernel_pool_core { struct { int mode; unsigned char data[1]; size_t data_len; } inode_table[1]; int committed_txg; };
#define tidefs_posix_vfs_pool_core_from_sb(s) NULL
#define IS_ERR(p) (!(p))
#define PTR_ERR(p) (-EIO)
#define tidefs_kernel_pool_find_index_by_ino(p,i) 0
#define S_ISREG(m) 1
#define tidefs_kernel_pool_persist_state(p) 0
#define generic_file_write_iter(i,v) (-EINVAL)

static bool ilock, mlock;
static unsigned char disk[2048], src[1024];
static size_t readable, pre, post, fenced;
static int engine_reply, engine_calls, sync_calls, map_error;
static bool fail_pre, fail_post, fail_alloc;
#define inode_lock(i) (assert(!ilock), ilock=true)
#define inode_unlock(i) (assert(ilock && !mlock), ilock=false)
#define filemap_invalidate_lock(m) (assert(ilock && !mlock), mlock=true)
#define filemap_invalidate_unlock(m) (assert(mlock), mlock=false)
#define generic_write_checks(k,v) (assert(ilock && !mlock), (ssize_t)iov_iter_count(v))
#define generic_write_sync(k,n) (assert(!ilock && !mlock), sync_calls++, (n))
#define kmalloc(n,f) (fail_alloc ? NULL : malloc(n))
#define kfree free
#define mapping_set_error(m,r) (map_error=(r))
#define tidefs_posix_vfs_pagecache_raise_fence(i,p,n,r) (assert(ilock && mlock), fenced=(n))
static size_t copy_from_iter(void *dst, size_t n, struct iov_iter *v)
{
    assert(ilock && !mlock && n <= iov_iter_count(v));
    if (n > readable) n = readable;
    memcpy(dst, src+v->used, n); v->used += n; return n;
}
static int tidefs_posix_vfs_flush_invalidate_pagecache_range(struct inode *i, loff_t pos, size_t n)
{
    assert(i && ilock && mlock && pos == 256 && n);
    if (!pre) { pre=n; return fail_pre ? -EBUSY : 0; }
    post=n; return fail_post ? -EIO : 0;
}
static int tidefs_posix_vfs_engine_write(int ino, int id, u64 at, const unsigned char *buf, u32 n)
{
    assert(ilock && mlock && ino == 5 && id == 17 && at == 256 && pre == n);
    engine_calls++; assert(n == readable && !memcmp(buf, src, n));
    if (engine_reply > 0 && (u32)engine_reply <= n) memcpy(disk+at,buf,engine_reply);
    return engine_reply;
}
#include "write.inc"

static void check(size_t request, size_t available, int reply, ssize_t expected)
{
    struct tidefs_posix_vfs_mount m={true}; struct super sb={&m};
    struct inode inode={&sb, 5, 0, 257}; struct tidefs_posix_vfs_open_file_state h={5,17,false};
    struct file file={&inode,&h}; struct kiocb io={&file,256,IOCB_DIRECT}; struct iov_iter v={0,request};
    size_t committed=expected > 0 ? (size_t)expected : 0;
    memset(disk, 0, sizeof(disk)); pre=post=fenced=0; engine_calls=sync_calls=map_error=0;
    readable=available; engine_reply=reply;
    assert(tidefs_posix_vfs_file_write_iter(&io,&v) == expected);
    assert(!ilock && !mlock && v.used == committed && io.ki_pos == (loff_t)(256+committed));
    assert(inode.size == (loff_t)(committed ? 256+committed : 257) && h.times_dirty == !!committed);
    assert(post == committed && fenced == committed && sync_calls == !!committed);
    assert(engine_calls == (!fail_alloc && !fail_pre && available != 0));
    assert(map_error == (committed && fail_post ? -EIO : 0));
    for (size_t i=0; i<sizeof(disk); i++) assert(disk[i] == (i>=256 && i<256+committed ? src[i-256] : 0));
    assert(pre == (fail_alloc ? 0 : available));
}
int main(void)
{
    for (size_t i=0; i<sizeof(src); i++) src[i]=1+i%239;
    for (size_t n=64; n<=1024; n*=4) {
        check(n,0,0,-EFAULT);
        for (size_t copied=n/2; copied<=n; copied*=2) {
            check(n,copied,-ENOSPC,-ENOSPC); check(n,copied,0,-EIO); check(n,copied,copied+1,-EIO);
            check(n,copied,copied/2,copied/2); check(n,copied,copied,copied);
            fail_pre=true; check(n,copied,copied,-EBUSY); fail_pre=false;
            fail_post=true; check(n,copied,copied,copied); fail_post=false;
        }
    }
    fail_alloc=true; check(1024,1024,1024,-ENOMEM);
    puts("K7 direct write: copy outside the mapping lock; iterator, cursor and bytes agree with the committed prefix");
    return 0;
}
