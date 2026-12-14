// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Hold a selected kernel request between receive and dispatch in the test holder. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <linux/fuse.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t (*real_read)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    struct fuse_in_header header;
    struct stat stream, device;
    const char *arm = getenv("TIDEFS_TEST_FUSE_OPEN_ARM");
    if (!real_read)
        _exit(80);
    ssize_t n = real_read(fd, buf, count);
    if (n < (ssize_t)sizeof(header) || !arm || access(arm, F_OK) != 0)
        return n;
    memcpy(&header, buf, sizeof(header));
    int rename = getenv("TIDEFS_TEST_FUSE_RENAME") != NULL;
    unsigned opcode = getenv("TIDEFS_TEST_FUSE_OPENDIR") ? FUSE_OPENDIR : FUSE_OPEN;
    int match = rename ? header.opcode == FUSE_RENAME || header.opcode == FUSE_RENAME2
                       : header.opcode == opcode;
    if (!match || header.len != (size_t)n ||
        fstat(fd, &stream) || stat("/dev/fuse", &device) ||
        !S_ISCHR(stream.st_mode) || stream.st_rdev != device.st_rdev || unlink(arm))
        return n;
    const char *held = getenv("TIDEFS_TEST_FUSE_OPEN_HELD");
    const char *resume = getenv("TIDEFS_TEST_FUSE_OPEN_RESUME");
    if (!held || !resume)
        _exit(81);
    FILE *marker = fopen(held, "wx");
    if (!marker || fprintf(marker, "%llu\n", (unsigned long long)header.nodeid) < 0 || fclose(marker))
        _exit(82);
    for (unsigned i = 0; i < 8000; i++) {
        if (unlink(resume) == 0)
            return n;
        usleep(1000);
    }
    _exit(83);
}
