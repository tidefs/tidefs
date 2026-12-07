/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Fault injection runs only in the second, disposable boot. Persist the first
 * 88 bytes of the actual takeover descriptor and do not return to TideFS. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define LABEL (1<<20)
#define FRAME 4096
#define PART 88
static ssize_t write_with_cut(const char *symbol, int fd, const void *buf, size_t n, off64_t off)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, symbol);
    if (!real) _exit(11);
    if (n != FRAME || memcmp(buf, "TIDEROOT", 8) != 0)
        return real(fd, buf, n, off);
    const char *member = getenv("M2_MEMBER"), *kind = getenv("M2_KIND");
    struct stat a, b;
    if (!member || !kind || stat(member, &a) || fstat(fd, &b) ||
        b.st_dev != a.st_dev || b.st_ino != a.st_ino ||
        off < b.st_size-LABEL || off >= b.st_size-LABEL+3*FRAME)
        _exit(12);
    unsigned char before[FRAME], after[FRAME];
    if (pread(fd, before, FRAME, off) != FRAME ||
        memcmp(buf, before, PART) == 0 || real(fd, buf, PART, off) != PART ||
        fdatasync(fd) || pread(fd, after, FRAME, off) != FRAME ||
        memcmp(after, buf, PART) != 0 || memcmp(after+PART, before+PART, FRAME-PART) != 0)
        _exit(13);
    uint64_t generation;
    memcpy(&generation, (const char *)buf+56, sizeof(generation));
    if (dprintf(STDERR_FILENO, "M2:torn-%s offset=%lld generation=%llu\n",
                kind, (long long)off, (unsigned long long)generation) <= 0) _exit(14);
    for (;;) pause();
}
ssize_t pwrite(int fd, const void *buf, size_t n, off_t off)
{
    return write_with_cut("pwrite", fd, buf, n, off);
}
ssize_t pwrite64(int fd, const void *buf, size_t n, off64_t off)
{
    return write_with_cut("pwrite64", fd, buf, n, off);
}
