/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* VM fixture only. Stop just before the specified ordered root-copy write. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

#define BLOCK 4096
#define LABEL_AREA (1ULL << 20)

static uint64_t generation(const unsigned char *root)
{
    uint64_t g = 0;
    for (unsigned i = 0; i < 8; ++i)
        g |= (uint64_t)root[56 + i] << (8 * i);
    return g;
}

/* A takeover also rotates the allocator. That is not replay of the edit.
 * Match only the next generation with a changed catalog placement. The
 * original primary still supplies the exact predecessor at either cut. */
static int catalog_edit(int fd, const unsigned char *next)
{
    unsigned char roots[2][BLOCK];
    for (unsigned i = 0; i < 2; ++i)
        if (pread(fd, roots[i], BLOCK, (i + 1) * BLOCK) != BLOCK ||
            memcmp(roots[i], "TIDEROOT", 8))
            _exit(84);
    unsigned current = generation(roots[1]) > generation(roots[0]);
    return generation(next) == generation(roots[current]) + 1 &&
           memcmp(next + 136, roots[current] + 136, 8);
}

ssize_t pwrite64(int fd, const void *buf, size_t len, off64_t off)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real)
        _exit(80);
    const char *cut = getenv("TIDEFS_TEST_ROOT_COPY");
    if (cut && (!strcmp(cut, "primary") ||
                (!strcmp(cut, "backup") && access("/run/hold-root-copy", F_OK) == 0)) && len == BLOCK && !memcmp(buf, "TIDEROOT", 8)) {
        struct stat target, dest;
        if (stat("/dev/vdb", &target) || fstat(fd, &dest))
            _exit(81);
        if (S_ISBLK(dest.st_mode) && S_ISBLK(target.st_mode) && dest.st_rdev == target.st_rdev) {
            uint64_t size;
            if (off < 0 || ioctl(fd, BLKGETSIZE64, &size) || size < 2 * LABEL_AREA)
                _exit(82);
            uint64_t start = !strcmp(cut, "backup") ? size - LABEL_AREA : 0;
            if (((uint64_t)off == start + BLOCK || (uint64_t)off == start + 2 * BLOCK) &&
                catalog_edit(fd, buf)) {
                if (dprintf(STDERR_FILENO, "FS-HOLD-ROOT %s %llu\n", cut,
                            (unsigned long long)off) < 0)
                    _exit(83);
                for (;;)
                    pause();
            }
        }
    }
    return real(fd, buf, len, off);
}
