// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_writev)(int, const struct iovec *, int);
/* INIT enters and replies on the same thread in the qualified mount. */
static _Thread_local uint64_t init_unique;
static dev_t fuse_device;
static int output = -1;

__attribute__((constructor)) static void start(void)
{
    real_read = dlsym(RTLD_NEXT, "read");
    real_writev = dlsym(RTLD_NEXT, "writev");
    const char *path = getenv("TIDEFS_ARENA_QA_WRITE_FLAGS");
    struct stat dev;
    if (!real_read || !real_writev || !path || stat("/dev/fuse", &dev) || !S_ISCHR(dev.st_mode)) _exit(191);
    fuse_device = dev.st_rdev;
    output = open(path, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (output < 0) _exit(192);
}

static int is_fuse(int fd)
{
    struct stat dev;
    return !fstat(fd, &dev) && S_ISCHR(dev.st_mode) && dev.st_rdev == fuse_device;
}

static void record(const void *buffer, size_t count)
{
    struct fuse_in_header header;
    if (count < sizeof(header)) _exit(193);
    memcpy(&header, buffer, sizeof(header));
    if (header.len != count) _exit(194);
    const unsigned char *body = (const unsigned char *)buffer + sizeof(header);
    size_t left = count - sizeof(header);
    uint64_t fh, offset = 0;
    uint32_t size = 0;
    uint32_t flags = 0, write_flags = 0;
    char op;
    switch (header.opcode) {
    case FUSE_INIT:
        init_unique = header.unique;
        return;
    case FUSE_WRITE: {
        struct fuse_write_in write;
        if (left < sizeof(write)) _exit(195);
        memcpy(&write, body, sizeof(write));
        fh = write.fh;
        flags = write.flags;
        write_flags = write.write_flags;
        if (write.size != left - sizeof(write)) _exit(199);
        offset = write.offset;
        size = write.size;
        op = 'W';
        break;
    }
    case FUSE_FSYNCDIR:
    case FUSE_FSYNC: {
        struct fuse_fsync_in sync;
        if (left < sizeof(sync)) _exit(196);
        memcpy(&sync, body, sizeof(sync));
        fh = sync.fh;
        flags = sync.fsync_flags;
        op = header.opcode == FUSE_FSYNC ? 'S' : 'D';
        break;
    }
    case FUSE_FLUSH:
    case FUSE_RELEASE:
        if (left < sizeof(fh)) _exit(197);
        memcpy(&fh, body, sizeof(fh));
        op = header.opcode == FUSE_FLUSH ? 'F' : 'R';
        break;
    default:
        return;
    }
    if (dprintf(output, "%c %llu %u %u %llu %u\n", op, (unsigned long long)fh, flags, write_flags,
                (unsigned long long)offset, size) < 0) _exit(198);
}

ssize_t read(int fd, void *buffer, size_t size)
{
    ssize_t count = real_read(fd, buffer, size);
    int saved = errno;
    if (count > 0 && is_fuse(fd))
        record(buffer, (size_t)count);
    errno = saved;
    return count;
}

ssize_t writev(int fd, const struct iovec *iov, int count)
{
    ssize_t written = real_writev(fd, iov, count);
    int saved = errno;
    if (written > 0 && init_unique && count > 0 && iov[0].iov_len == sizeof(struct fuse_out_header) && is_fuse(fd)) {
        struct fuse_out_header header;
        memcpy(&header, iov[0].iov_base, sizeof(header));
        if (header.unique == init_unique) {
            struct fuse_init_out init;
            if (header.error || count != 2 || iov[1].iov_len < sizeof(init) || written != (ssize_t)header.len)
                _exit(200);
            memcpy(&init, iov[1].iov_base, sizeof(init));
            if (dprintf(output, "INIT %u %u %u %u\n", init.minor, init.flags & FUSE_MAX_PAGES ? 1 : 0,
                        init.max_write, init.max_pages) < 0) _exit(201);
            init_unique = 0;
        }
    }
    errno = saved;
    return written;
}
