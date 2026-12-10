/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define BLOCK 4096
#define LABEL (1024 * 1024)
#define MAX_ROWS 50
static int member = -1;
static off64_t primary, backup;
static unsigned char expected[(MAX_ROWS + 1) * BLOCK];
static size_t len;
static int primary_written;

static uint64_t le64(const unsigned char *p)
{
    uint64_t v = 0;
    for (unsigned i = 0; i < 8; ++i) v |= (uint64_t)p[i] << (8 * i);
    return v;
}

static void pause_for_cut(const char *phase, uint64_t generation)
{
    int fd = open("/dev/console", O_WRONLY | O_CLOEXEC);
    if (fd < 0 || dprintf(fd, "M3B:height-recut-%s generation=%llu\n",
                          phase, (unsigned long long)generation) <= 0 || close(fd)) _exit(80);
    raise(SIGSTOP);
    _exit(81);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t at)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    const char *phase = getenv("M3B_HEIGHT_RECUT"), *base = getenv("M3B_HEIGHT_BASE");
    const char *path = getenv("M3B_HEIGHT_MEMBER");
    const unsigned char *b = buf;
    if (!real) _exit(82);
    if (!phase || !base || !path || count < BLOCK || memcmp(b, "TIDEROOT", 8))
        return real(fd, buf, count, at);
    char *end;
    uint64_t seed = strtoull(base, &end, 10);
    if (!seed || *end) _exit(83);
    uint64_t g = le64(b + 56);
    struct stat wanted, actual;
    if (stat(path, &wanted) || fstat(fd, &actual)) _exit(84);
    if (wanted.st_dev != actual.st_dev || wanted.st_ino != actual.st_ino || g != seed + 1)
        return real(fd, buf, count, at);
    if (!S_ISREG(actual.st_mode) || actual.st_size != 64 * LABEL || le64(b + 64) != seed ||
        b[328] == 0 || b[328] > MAX_ROWS) _exit(85);
    const char *parent = getenv("M3B_HEIGHT_PARENT");
    const char digits[] = "0123456789abcdef";
    if (!parent || strlen(parent) != 64) _exit(93);
    for (unsigned i = 0; i < 32; ++i) {
        if (parent[2 * i] != digits[b[72 + i] >> 4] ||
            parent[2 * i + 1] != digits[b[72 + i] & 15]) _exit(94);
    }
    off64_t p = (3 + (MAX_ROWS + 1) * (g % 3)) * BLOCK;
    off64_t a = actual.st_size - LABEL + p;
    if (!len && at == a && count == (1U + b[328]) * BLOCK) {
        if (!strcmp(phase, "before")) pause_for_cut(phase, g);
        if (strcmp(phase, "after")) _exit(86);
        primary = p;
        backup = a;
        len = count;
        member = fd;
        memcpy(expected, buf, len);
    } else if (len && fd == member && at == primary && count == BLOCK &&
               !memcmp(expected, buf, BLOCK)) {
        if (real(fd, buf, count, at) != (ssize_t)count) _exit(87);
        primary_written = 1;
        return count;
    } else {
        _exit(88);
    }
    if (real(fd, buf, count, at) != (ssize_t)count) _exit(89);
    return count;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(90);
    int rc = real(fd);
    if (rc == 0 && fd == member && len && primary_written) {
        unsigned char observed[BLOCK];
        /* Check both exact durable copies before the owner can return. */
        for (size_t i = 0; i < len; i += BLOCK) {
            if (pread64(fd, observed, BLOCK, backup + i) != BLOCK ||
                memcmp(observed, expected + i, BLOCK)) _exit(91);
        }
        if (pread64(fd, observed, BLOCK, primary) != BLOCK ||
            memcmp(observed, expected, BLOCK)) _exit(92);
        pause_for_cut("after", le64(expected + 56));
    }
    return rc;
}
