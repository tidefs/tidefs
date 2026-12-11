/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

enum { PAGE = 4096, MIB = 1 << 20, GRANT = 8 * MIB, VOLUME = 112 };
static unsigned char expected[MIB] __attribute__((aligned(PAGE)));
static unsigned char got[MIB] __attribute__((aligned(PAGE)));
static const char *files[] = {"/mnt/reserved", "/mnt/child/reserved"};
static void fail(const char *s) { perror(s); exit(1); }
static void sync_fd(int fd) { if (fsync(fd)) fail("fsync"); }

/* Distinct incompressible bytes per file and page, independent of write size. */
static void pattern(unsigned object, int offset, int len) {
    for (int i = 0; i < len; i += PAGE) {
        uint32_t x = (object + 1) * 0x9e3779b9u + (offset + i) / PAGE;
        for (int j = 0; j < PAGE; ++j) {
            x ^= x << 13; x ^= x >> 17; x ^= x << 5; expected[i + j] = x;
        }
    }
}
static void check(int fd, unsigned object, int offset, int live) {
    pattern(object, offset, live);
    memset(expected + live, 0, MIB - live);
    if (pread(fd, got, MIB, offset) != MIB) fail("read recovered MiB");
    if (memcmp(expected, got, MIB)) {
        fprintf(stderr, "wrong recovered bytes: object %u offset %d\n", object, offset);
        exit(1);
    }
}
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    int seed = !strcmp(argv[1], "seed"), resume = !strcmp(argv[1], "resume");
    if (!seed && !resume && strcmp(argv[1], "final")) return 2;
    char *end;
    long blocks = strtol(argv[2], &end, 10);
    if (!*argv[2] || *end || (seed ? blocks != 0 : blocks <= 0 || blocks >= VOLUME)) return 2;
    int f[2], disk = open(getenv("M2_MIXED_DISK"), O_RDWR | O_DIRECT);
    if (disk < 0) fail("open attached volume");
    int spent = seed ? 0 : resume ? GRANT / 2 : GRANT;
    for (int i = 0; i < 2; ++i) {
        f[i] = open(files[i], O_DIRECT | O_RDWR | (seed ? O_CREAT | O_EXCL : 0), 0600);
        if (f[i] < 0) fail(files[i]);
        if (seed) {
            if (fallocate(f[i], 0, 0, GRANT)) fail("reserve file");
            sync_fd(f[i]);
            int dir = open(i ? "/mnt/child" : "/mnt", O_RDONLY | O_DIRECTORY);
            if (dir < 0) fail("open directory");
            sync_fd(dir); if (close(dir)) fail("close directory");
        } else {
            struct stat st;
            if (fstat(f[i], &st)) fail("stat recovered file");
            if (st.st_size != GRANT) { fputs("wrong recovered size\n", stderr); return 1; }
            for (int p = 0; p < GRANT; p += MIB) check(f[i], i, p, p < spent ? MIB : 0);
        }
    }
    if (seed) {
        for (; blocks < VOLUME; ++blocks) {
            pattern(2, blocks * MIB, MIB);
            ssize_t n = pwrite(disk, expected, MIB, blocks * MIB);
            if (n < 0 && errno == ENOSPC) break;
            if (n != MIB) fail("write volume MiB");
        }
        if (!blocks || blocks == VOLUME) { fputs("volume did not fill to refusal\n", stderr); return 1; }
        sync_fd(disk);
        printf("M2:grant-volume-synced %ld\n", blocks); fflush(stdout);
    } else {
        for (int i = 0; i <= blocks; ++i) check(disk, 2, i * MIB, i < blocks ? MIB : 0);
        printf("M2:grant-recovered %d %ld\n", spent, blocks); fflush(stdout);
    }
    if (!seed && !resume) return 0;
    int limit = seed ? GRANT / 2 : GRANT;
    while (spent < limit) {
        int len = spent / PAGE % 3 == 0 ? PAGE : 2 * PAGE;
        if (len > limit - spent) len = limit - spent;
        for (int i = 0; i < 2; ++i) {
            pattern(i, spent, len);
            if (pwrite(f[i], expected, len, spent) != len) {
                fprintf(stderr, "file %d offset %d: ", i, spent); fail("spend reservation");
            }
            sync_fd(f[i]);
        }
        spent += len;
    }
    printf("M2:grant-files-synced %d\n", spent); fflush(stdout);
    for (;;) pause(); /* Hold all three descriptors until the host cuts the VM. */
}
