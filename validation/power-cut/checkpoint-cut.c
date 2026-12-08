/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static _Thread_local int root_fd = -1;
static _Thread_local off_t root_offset;
static _Thread_local uint64_t root_generation;

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(20);
    ssize_t n = real(fd, buf, count);
    if (n >= 18 && memcmp(buf, "TFSPOOL1\x02\x00", 10) == 0 && access("/arm", F_OK) == 0) {
        struct stat target, opened;
        const char *member = access("/cut-on-b", F_OK) == 0 ? "/dev/vdb" : "/dev/vda";
        if (stat(member, &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(21);
        if (opened.st_rdev != target.st_rdev) return n;
        if (root_fd != -1) _exit(21);
        root_fd = fd;
        root_offset = lseek(fd, 0, SEEK_CUR) - n;
        memcpy(&root_generation, (const char *)buf + 10, sizeof(root_generation));
        root_generation = le64toh(root_generation);
        if (root_offset < 0 || !root_generation) _exit(22);
    }
    return n;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(23);
    int rc = real(fd);
    if (rc != 0 || fd != root_fd) return rc;
    unsigned char header[18];
    uint64_t generation;
    if (pread(fd, header, sizeof(header), root_offset) != sizeof(header) ||
        memcmp(header, "TFSPOOL1\x02\x00", 10) != 0) _exit(24);
    memcpy(&generation, header + 10, sizeof(generation));
    if (le64toh(generation) != root_generation) _exit(25);
    int console = open("/dev/console", O_WRONLY);
    if (console < 0 || dprintf(console, "M2:fuse-root-payload-durable offset=%lld generation=%llu\n",
                             (long long)root_offset, (unsigned long long)root_generation) <= 0)
        _exit(26);
    for (;;) pause();
}
