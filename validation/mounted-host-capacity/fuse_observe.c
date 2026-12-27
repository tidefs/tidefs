/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fuse.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

/* Owner only, native FUSE transport. Observe a successful device read or
 * reply write; never change its bytes, scheduling, or return value. */
static int log_fd = -1;
static dev_t fuse_rdev;

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("CAPACITY_FUSE_LOG");
    struct stat dev;
    if (!path || stat("/dev/fuse", &dev) || !S_ISCHR(dev.st_mode)) _exit(80);
    fuse_rdev = dev.st_rdev;
    log_fd = open(path, O_WRONLY | O_APPEND | O_CLOEXEC | O_NOFOLLOW);
    if (log_fd < 0) _exit(81);
}

static int is_fuse(int fd)
{
    struct stat dev;
    return log_fd >= 0 && !fstat(fd, &dev) && S_ISCHR(dev.st_mode) && dev.st_rdev == fuse_rdev;
}

static void record(char direction, int fd, uint64_t unique, int value, uint32_t pid,
                   uint64_t node, uint64_t fh, uint32_t flags)
{
    char row[128];
    int n = snprintf(row, sizeof row, "%c %d %" PRIu64 " %d %" PRIu32
                     " %" PRIu64 " %" PRIu64 " %" PRIu32 "\n",
                     direction, fd, unique, value, pid, node, fh, flags);
    if (n <= 0 || (size_t)n >= sizeof row || write(log_fd, row, (size_t)n) != n) _exit(82);
}

ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t n = syscall(SYS_read, fd, buf, count);
    int saved = errno;
    struct fuse_in_header h;
    if (n >= (ssize_t)sizeof h && is_fuse(fd)) {
        memcpy(&h, buf, sizeof h);
        if (h.len != (size_t)n) _exit(83);
        switch (h.opcode) {
        case FUSE_WRITE:
        case FUSE_READ: {
            /* The read and write request start with the same four fields:
               fh, offset, size, read_flags or write_flags. No payload. */
            struct { uint64_t fh, offset; uint32_t size, flags; } io;
            if ((size_t)n < sizeof h + sizeof io) _exit(86);
            memcpy(&io, (const char *)buf + sizeof h, sizeof io);
            record('Q', fd, h.unique, (int)h.opcode, h.pid, h.nodeid, io.fh, io.flags);
            if (h.opcode == FUSE_READ && (size_t)n >= sizeof h + sizeof(struct fuse_read_in)) {
                struct fuse_read_in in;
                memcpy(&in, (const char *)buf + sizeof h, sizeof in);
                if (in.flags & O_NOATIME)
                    record('O', fd, h.unique, FUSE_READ, h.pid, h.nodeid, in.fh, in.flags);
            }
            break;
        }
        case FUSE_INTERRUPT: {
            struct fuse_interrupt_in in;
            if ((size_t)n < sizeof h + sizeof in) _exit(87);
            memcpy(&in, (const char *)buf + sizeof h, sizeof in);
            record('Q', fd, h.unique, FUSE_INTERRUPT, h.pid, h.nodeid, in.unique, 0);
            break;
        }
        case FUSE_SETATTR: {
            struct fuse_setattr_in in;
            if ((size_t)n < sizeof h + sizeof in) _exit(88);
            memcpy(&in, (const char *)buf + sizeof h, sizeof in);
            record('Q', fd, h.unique, FUSE_SETATTR, h.pid, h.nodeid, in.fh, in.valid);
            break;
        }
        case FUSE_GETATTR:
        case FUSE_RELEASE:
        case FUSE_FSYNC:
        case FUSE_FLUSH:
        case FUSE_RELEASEDIR:
        case FUSE_FSYNCDIR:
        case 50: /* FUSE_SYNCFS, including build hosts with older UAPI headers */
            record('Q', fd, h.unique, (int)h.opcode, h.pid, h.nodeid, 0, 0);
            break;
        }
    }
    errno = saved;
    return n;
}

ssize_t writev(int fd, const struct iovec *iov, int count)
{
    ssize_t n = syscall(SYS_writev, fd, iov, count);
    int saved = errno;
    struct fuse_out_header h;
    if (n >= (ssize_t)sizeof h && count > 0 && is_fuse(fd)) {
        if (iov[0].iov_len < sizeof h) _exit(84);
        memcpy(&h, iov[0].iov_base, sizeof h);
        if (h.len != (size_t)n) _exit(85);
        if (h.unique) record('A', fd, h.unique, h.error, 0, 0, 0, 0);
    }
    errno = saved;
    return n;
}
