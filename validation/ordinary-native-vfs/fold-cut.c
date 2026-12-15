/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

enum { CHOICE_BYTES = 216, RECEIPT_END = 48, INTENT_END = 184 };

static uint64_t le64(const unsigned char *p)
{
    uint64_t n;
    memcpy(&n, p, sizeof n);
    return le64toh(n);
}

static int is_member(int fd)
{
    struct stat expected, file;
    return !stat("/dev/vda", &expected) && !fstat(fd, &file) &&
        S_ISBLK(file.st_mode) && expected.st_rdev == file.st_rdev;
}

static int exact_key(const unsigned char *p, const char *key)
{
    static const char hex[] = "0123456789abcdef";
    for (size_t i = 0; i < 32; ++i)
        if (key[2*i] != hex[p[i] >> 4] || key[2*i+1] != hex[p[i] & 15])
            return 0;
    return 1;
}

static void cut(const char *marker)
{
    size_t size = strlen(marker);
    int signal = open("/dev/ttyS1", O_WRONLY | O_CLOEXEC);
    if (signal < 0 || write(signal, marker, size) != (ssize_t)size) _exit(82);
    close(signal);
    for (;;) pause();
}

static int clears_selected_head(int fd, const unsigned char *next, const char *key)
{
    static const off64_t slots[] = {282624, 286720, 290816};
    const unsigned char empty[INTENT_END - RECEIPT_END] = {0};
    unsigned char prev[CHOICE_BYTES], other[CHOICE_BYTES], head[232];
    if (!is_member(fd) || memcmp(next + RECEIPT_END, empty, sizeof empty))
        return 0;
    if (pread64(fd, prev, sizeof prev, slots[0]) != sizeof prev) _exit(83);
    if (!memcmp(prev + RECEIPT_END, empty, sizeof empty) || !le64(prev + 8) ||
        le64(prev) == UINT64_MAX || le64(next) != le64(prev) + 1 ||
        memcmp(prev + 8, next + 8, RECEIPT_END - 8))
        return 0;
    for (size_t i = 1; i < sizeof slots / sizeof slots[0]; ++i)
        if (pread64(fd, other, sizeof other, slots[i]) != sizeof other ||
            memcmp(prev, other, sizeof prev)) _exit(84);
    uint64_t end = le64(prev + 136);
    if (end < 294912 + sizeof head || end > INT64_MAX ||
        pread64(fd, head, sizeof head, (off64_t)(end - sizeof head)) != sizeof head ||
        memcmp(head, "VLOSREC1\3\0\1\0", 12) || le64(head + 24) != 8 ||
        le64(head + 16) != le64(prev + 144) ||
        !exact_key(head + 56, key))
        _exit(85);
    return 1;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    const unsigned char *p = buf;
    const char *key = getenv("TIDEFS_TEST_CUT_HEAD");
    const char *clear_key = getenv("TIDEFS_TEST_CUT_INTENT_CLEAR");
    if (!real) _exit(80);
    if (clear_key && strlen(clear_key) == 64 && offset == 290816 &&
        count == CHOICE_BYTES && clears_selected_head(fd, p, clear_key))
        cut("M3:ordinary-fold-before-intent-clear\n");
    if (key && strlen(key) == 64 && offset >= 294912 && count >= 224 &&
        !memcmp(p, "VLOSREC1\3\0\2\0", 12) && exact_key(p + 56, key)) {
        if (!is_member(fd)) _exit(81);
        cut("M3:ordinary-fold-before-head-retire\n");
    }
    return real(fd, buf, count, offset);
}
