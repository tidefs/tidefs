// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/mman.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

enum { FILES = 32, PASSES = 8, CAP = (1 << 20) + 3333 };
static unsigned char expected[FILES][CAP], actual[CAP];
static const size_t lengths[] = {3072, 8192, (512 << 10) + 2117, CAP};

static void check(int ok, const char *what)
{
    if (!ok) {
        fprintf(stderr, "%s (errno=%d: %s)\n", what, errno, strerror(errno));
        exit(1);
    }
}

static uint64_t now(void)
{
    struct timespec t;
    check(!clock_gettime(CLOCK_MONOTONIC, &t), "clock_gettime");
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static void name(char path[16], unsigned i)
{
    snprintf(path, 16, "entry-%u", i);
}

static void fill(unsigned i, size_t start, size_t len)
{
    uint32_t x = 1u + 34567891u * i + (uint32_t)start;
    for (size_t j = start; j < start + len; ++j) {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        expected[i][j] = (unsigned char)x;
    }
}

static void prepare(void)
{
    for (unsigned i = 0; i < FILES; ++i) {
        if (i % 4 != 3) {
            fill(i, 0, lengths[i % 4]);
        } else {
            fill(i, 0, 128 << 10);
            fill(i, 512 << 10, 4096);
            fill(i, 1 << 20, 3333);
        }
    }
}

static void put(int fd, unsigned i, size_t start, size_t len)
{
    check(pwrite(fd, expected[i] + start, len, (off_t)start) == (ssize_t)len, "write fixture");
}

static void seed(void)
{
    for (unsigned i = 0; i < FILES; ++i) {
        char path[16];
        name(path, i);
        int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0644);
        check(fd >= 0, path);
        if (i % 4 != 3) {
            put(fd, i, 0, lengths[i % 4]);
        } else {
            put(fd, i, 0, 128 << 10);
            put(fd, i, 512 << 10, 4096);
            put(fd, i, 1 << 20, 3333);
        }
        check(!fsync(fd) && !close(fd), "sync fixture");
    }
}

static int pages(int fd, uint64_t *cached)
{
    struct cachestat_range range = {0, 0};
    struct cachestat stats;
    if (!syscall(SYS_cachestat, fd, &range, &stats, 0)) {
        *cached += stats.nr_cache;
        return 1;
    }
    check(errno == ENOSYS || errno == EOPNOTSUPP, "observe cache residency");
    return 0;
}

static void drop(unsigned pass)
{
    uint64_t before = 0, after = 0;
    unsigned observed = 0;
    for (unsigned i = 0; i < FILES; ++i) {
        char path[16];
        name(path, i);
        int fd = open(path, O_RDONLY | O_CLOEXEC);
        check(fd >= 0, path);
        unsigned have_pages = pages(fd, &before);
        int err = posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED);
        if (err) {
            errno = err;
            check(0, "discard clean file pages");
        }
        check(pages(fd, &after) == (int)have_pages, "consistent residency observation");
        observed += have_pages;
        check(!close(fd), "close discard descriptor");
    }
    printf("DISCARD %u %u %" PRIu64 " %" PRIu64 "\n", pass, observed, before, after);
}

static void read_file(unsigned i)
{
    char path[16];
    name(path, i);
    size_t len = lengths[i % 4];
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    check(fd >= 0, path);
    size_t off = 0;
    while (off < len) {
        ssize_t got = read(fd, actual + off, len - off);
        check(got > 0, "read exact length");
        off += (size_t)got;
    }
    unsigned char byte;
    check(read(fd, &byte, 1) == 0, "check EOF");
    check(!close(fd), "close file");
    check(!memcmp(actual, expected[i], len), "compare bytes, including holes");
}

static void verify_shape(void)
{
    for (unsigned i = 0; i < FILES; ++i) {
        char path[16];
        struct stat st;
        name(path, i);
        check(!stat(path, &st) && S_ISREG(st.st_mode) && (st.st_mode & 0777) == 0644 &&
              (uint64_t)st.st_size == lengths[i % 4], "mounted file shape");
        printf("SHAPE %u %" PRIuMAX " %" PRIuMAX "\n", i, (uintmax_t)st.st_ino, (uintmax_t)st.st_size);
    }
}

int main(int argc, char **argv)
{
    check(argc == 3 || argc == 4, "usage: payback seed|resident|discard DIRECTORY [ORDER]");
    check(!chdir(argv[2]), "enter mount");
    prepare();
    if (!strcmp(argv[1], "seed")) {
        check(argc == 3, "seed arguments");
        seed();
        return 0;
    }
    int discard = !strcmp(argv[1], "discard");
    check(discard || !strcmp(argv[1], "resident"), "unknown pass mode");
    check(argc == 4 && strlen(argv[3]) == FILES, "file order");
    const char digits[] = "0123456789abcdefghijklmnopqrstuv";
    unsigned order[FILES];
    uint32_t seen = 0;
    for (unsigned i = 0; i < FILES; ++i) {
        const char *n = strchr(digits, argv[3][i]);
        check(n && !(seen & (UINT32_C(1) << (n - digits))), "unique file order");
        order[i] = (unsigned)(n - digits);
        seen |= UINT32_C(1) << order[i];
    }
    for (unsigned pass = 1; pass <= PASSES; ++pass) {
        if (discard && pass > 1)
            drop(pass);
        uint64_t start = now();
        for (unsigned j = 0; j < FILES; ++j)
            read_file(order[j]);
        uint64_t end = now();
        printf("PASS %u %" PRIu64 " %" PRIu64 "\n", pass, end - start, end);
    }
    verify_shape();
    return 0;
}
