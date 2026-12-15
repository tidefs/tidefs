/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <poll.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define RAW_CHOICE_BYTES 216

/* Fixed-size events, no payload capture. One ordinary foreground owner. */
enum { REQUEST = 1, REPLY, SELECTOR };
struct event {
    uint64_t kind, unique, inode, arg, value;
};
static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_writev)(int, const struct iovec *, int);
static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static int sink = -1;
static struct stat fuse, member;
static const char *gate;

__attribute__((constructor)) static void init(void)
{
    real_read = dlsym(RTLD_NEXT, "read");
    real_writev = dlsym(RTLD_NEXT, "writev");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    const char *trace = getenv("READY_SYNC_TRACE");
    const char *target = getenv("READY_SYNC_MEMBER");
    if (!real_read || !real_writev || !real_pwrite64) _exit(191);
    if (!trace) return;
    if (!target || stat(target, &member) || stat("/dev/fuse", &fuse)) _exit(192);
    sink = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (sink < 0) _exit(193);
    gate = getenv("READY_SYNC_GATE");
}

static int is_fuse(int fd)
{
    struct stat s;
    return sink >= 0 && !fstat(fd, &s) && S_ISCHR(s.st_mode) && s.st_rdev == fuse.st_rdev;
}

static void emit(struct event e)
{
    if (write(sink, &e, sizeof e) != sizeof e) _exit(194);
}

ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t n = real_read(fd, buf, count);
    const int saved = errno;
    if (n >= (ssize_t)sizeof(struct fuse_in_header) && is_fuse(fd)) {
        struct fuse_in_header h;
        memcpy(&h, buf, sizeof h);
        if (h.len != (size_t)n) _exit(195);
        unsigned ready = 0;
        if (h.opcode == FUSE_FSYNC) {
            struct pollfd p = { .fd = fd, .events = POLLIN };
            const int control = gate && unlink(gate) == 0;
            const int r = poll(&p, 1, control ? 5000 : 0);
            if (r < 0 || (control && !(p.revents & POLLIN))) _exit(196);
            ready = !!(p.revents & POLLIN);
        }
        emit((struct event){REQUEST, h.unique, h.nodeid, h.opcode, ready});
    }
    errno = saved;
    return n;
}

ssize_t writev(int fd, const struct iovec *iov, int count)
{
    const int saved = errno;
    struct fuse_out_header h;
    const int tracked = count > 0 && iov[0].iov_len >= sizeof h && is_fuse(fd);
    if (tracked) memcpy(&h, iov[0].iov_base, sizeof h);
    errno = saved;
    ssize_t n = real_writev(fd, iov, count);
    const int replied = errno;
    if (tracked) emit((struct event){REPLY, h.unique, 0, (uint64_t)(int64_t)h.error, n > 0});
    errno = replied;
    return n;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t n = real_pwrite64(fd, buf, count, offset);
    const int saved = errno;
    if (sink >= 0 && count == RAW_CHOICE_BYTES && (offset == 282624 || offset == 286720 || offset == 290816)) {
        struct stat s;
        if (!fstat(fd, &s) && s.st_dev == member.st_dev && s.st_ino == member.st_ino) {
            uint64_t gen;
            memcpy(&gen, buf, sizeof gen);
            if (n != RAW_CHOICE_BYTES) _exit(197);
            emit((struct event){SELECTOR, 0, 0, (uint64_t)offset, le64toh(gen)});
        }
    }
    errno = saved;
    return n;
}
