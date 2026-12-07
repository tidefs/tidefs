/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <assert.h>
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/types.h>

typedef int64_t loff_t_host;
#define loff_t loff_t_host
typedef uint64_t u64;
typedef uint32_t u32;
struct inode { void *i_mapping; };
struct file { struct inode *inode; };
struct kiocb { struct file *ki_filp; loff_t ki_pos; };
struct tidefs_posix_vfs_open_file_state { int fh_ino, fh_id; };
struct iov_iter { unsigned char *buf; size_t left; };
#define file_inode(f) ((f)->inode)
#define iov_iter_count(it) ((it)->left)
#define min_t(t,a,b) ((t)(a) < (t)(b) ? (t)(a) : (t)(b))
#define GFP_KERNEL 0
#define kfree free

enum fault { OK, ALLOC, ENGINE, OVERSIZE, EOF_REPLY, NO_COPY, PART_COPY };
static enum fault fault;
static int target, step, sync_error, syncs;
static loff_t first, last;

static int filemap_write_and_wait_range(void *mapping, loff_t start, loff_t end)
{
    (void)mapping; syncs++; first = start; last = end; return sync_error;
}
static void *kmalloc(size_t n, int flags)
{
    (void)flags; step++;
    return step == target && fault == ALLOC ? NULL : malloc(n);
}
static unsigned char byte(u64 at) { return 1 + at%251; }
static int tidefs_posix_vfs_engine_read(int ino, int id, u64 at, unsigned char *buf, u32 n)
{
    assert(ino == 11 && id == 23);
    if (step == target) {
        if (fault == ENGINE) return -EIO;
        if (fault == OVERSIZE) return (int)n+1;
        if (fault == EOF_REPLY) return 0;
    }
    for (u32 i = 0; i < n; i++) buf[i] = byte(at+i);
    return (int)n;
}
static size_t copy_to_iter(const void *src, size_t n, struct iov_iter *to)
{
    assert(n <= to->left);
    if (step == target && fault == NO_COPY) return 0;
    if (step == target && fault == PART_COPY) n /= 2;
    memcpy(to->buf, src, n); to->buf += n; to->left -= n;
    return n;
}

#include "direct.inc"

static void check(loff_t start, size_t request, ssize_t expected)
{
    struct inode inode = {0}; struct file file = {&inode};
    struct kiocb io = {&file, start};
    struct tidefs_posix_vfs_open_file_state handle = {11, 23};
    unsigned char *dst = calloc(request+1, 1);
    assert(dst); struct iov_iter iter = {dst, request};
    size_t used = expected > 0 ? (size_t)expected : 0;
    step = syncs = 0;
    assert(tidefs_posix_vfs_file_direct_engine_read(&io, &iter, &handle) == expected);
    assert(io.ki_pos == start+(loff_t)used && iter.buf == dst+used && iter.left == request-used);
    assert(syncs == (request != 0));
    if (syncs) {
        assert(first == start);
        assert(last == (request-1 > (u64)(LLONG_MAX-start) ? LLONG_MAX : start+(loff_t)(request-1)));
    }
    for (size_t i = 0; i <= request; i++) assert(dst[i] == (i < used ? byte((u64)start+i) : 0));
    free(dst);
}

int main(void)
{
    const size_t chunk = 128*1024, n = 2*chunk+512;
    for (target = 1; target <= 3; target++) {
        ssize_t prefix = (ssize_t)((target-1)*chunk);
        for (fault = OK; fault <= PART_COPY; fault++) {
            ssize_t rc = prefix;
            if (fault == OK) rc = (ssize_t)n;
            if (!prefix && fault == ALLOC) rc = -ENOMEM;
            if (!prefix && (fault == ENGINE || fault == OVERSIZE)) rc = -EIO;
            if (!prefix && fault == NO_COPY) rc = -EFAULT;
            if (fault == PART_COPY) rc += (target == 3 ? 512 : chunk)/2;
            check(37, n, rc);
        }
    }
    fault = OK; sync_error = -EIO; check(37, n, -EIO);
    sync_error = 0; check(37, 0, 0); check(LLONG_MAX-3, 512, 3); check(LLONG_MAX, 512, 0);
    assert(tidefs_posix_vfs_last_byte(LLONG_MAX, 1) == LLONG_MAX);
    puts("K7 direct read: returned prefix, iterator, bytes and cursor agree across chunk faults and EOF");
    return 0;
}
