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
#include <unistd.h>

static ssize_t (*real_read)(int, void *, size_t);
static dev_t fuse_device;
static int output = -1;

__attribute__((constructor)) static void start(void)
{
    real_read = dlsym(RTLD_NEXT, "read");
    const char *path = getenv("TIDEFS_ARENA_QA_WRITE_FLAGS");
    struct stat dev;
    if (!real_read || !path || stat("/dev/fuse", &dev) || !S_ISCHR(dev.st_mode)) _exit(191);
    fuse_device = dev.st_rdev;
    output = open(path, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (output < 0) _exit(192);
}

static void record(const void *buffer, size_t count)
{
    struct fuse_in_header header;
    if (count < sizeof(header)) _exit(193);
    memcpy(&header, buffer, sizeof(header));
    if (header.len != count) _exit(194);
    const unsigned char *body = (const unsigned char *)buffer + sizeof(header);
    size_t left = count - sizeof(header);
    uint64_t fh;
    uint32_t flags = 0, write_flags = 0;
    char op;
    switch (header.opcode) {
    case FUSE_WRITE: {
        struct fuse_write_in write;
        if (left < sizeof(write)) _exit(195);
        memcpy(&write, body, sizeof(write));
        fh = write.fh;
        flags = write.flags;
        write_flags = write.write_flags;
        op = 'W';
        break;
    }
    case FUSE_FSYNC: {
        struct fuse_fsync_in sync;
        if (left < sizeof(sync)) _exit(196);
        memcpy(&sync, body, sizeof(sync));
        fh = sync.fh;
        flags = sync.fsync_flags;
        op = 'S';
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
    if (dprintf(output, "%c %llu %u %u\n", op, (unsigned long long)fh, flags, write_flags) < 0) _exit(198);
}

ssize_t read(int fd, void *buffer, size_t size)
{
    ssize_t count = real_read(fd, buffer, size);
    int saved = errno;
    struct stat dev;
    if (count > 0 && !fstat(fd, &dev) && S_ISCHR(dev.st_mode) && dev.st_rdev == fuse_device)
        record(buffer, (size_t)count);
    errno = saved;
    return count;
}
