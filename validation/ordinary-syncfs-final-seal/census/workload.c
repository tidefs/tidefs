/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

enum { WIDTH = 64 * 1024, GUARD_BLOCKS = 128, TURNS = 64 };
static unsigned char expected[WIDTH], got[WIDTH];
static const char *files[] = {"a", "b"};

static void check(int ok, const char *why)
{
    if (!ok) { perror(why); exit(1); }
}

static uint64_t now(void)
{
    struct timespec ts;
    check(!clock_gettime(CLOCK_MONOTONIC, &ts), "clock");
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static void fill(unsigned seed)
{
    uint32_t v = seed;
    for (size_t i = 0; i < sizeof expected; ++i) {
        v = (v ^ (v << 13)); v = (v ^ (v >> 17)); v = (v ^ (v << 5));
        expected[i] = v >> 24;
    }
}

static void put(int fd, unsigned seed, off_t offset)
{
    fill(seed);
    check(pwrite(fd, expected, sizeof expected, offset) == sizeof expected, "write exact width");
}

static void get(int fd, unsigned seed, off_t offset)
{
    fill(seed);
    check(pread(fd, got, sizeof got, offset) == sizeof got && !memcmp(got, expected, sizeof got), "read exact bytes");
}

static void path(char *name, size_t size, unsigned turn)
{
    int n = snprintf(name, size, "dir-%03u", turn);
    check(n > 0 && (size_t)n < size, "format name");
}

int main(int argc, char **argv)
{
    check(argc == 2, "seed, bench or verify required");
    int seed = !strcmp(argv[1], "seed"), verify = !strcmp(argv[1], "verify");
    check(seed || verify || !strcmp(argv[1], "bench"), "unsupported phase");
    check(!chdir("/mnt"), "enter mount");
    int dir = open(".", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    check(dir >= 0, "open root");
    int fd[2];
    for (size_t i = 0; i < 2; ++i) {
        fd[i] = open(files[i], seed ? O_RDWR | O_CREAT | O_EXCL : (verify ? O_RDONLY : O_RDWR), 0640);
        check(fd[i] >= 0, "open data");
    }
    if (seed || verify) {
        int guard = open("guard", seed ? O_RDWR | O_CREAT | O_EXCL : O_RDONLY, 0640);
        check(guard >= 0, "open guard");
        for (int i = 0; i < GUARD_BLOCKS; ++i) {
            if (seed) put(guard, 3007 + i, (off_t)i * WIDTH);
            else get(guard, 3007 + i, (off_t)i * WIDTH);
        }
        if (seed) {
            for (int i = 0; i < 2; ++i) put(fd[i], 1001 + i, 0);
            check(!syncfs(dir), "seed syncfs");
        } else {
            struct stat st;
            check(!fstat(guard, &st) && st.st_size == GUARD_BLOCKS * WIDTH, "guard size");
            for (int i = 0; i < 2; ++i) {
                check(!fstat(fd[i], &st) && st.st_size == WIDTH, "data size");
                get(fd[i], 2000 + 2 * TURNS + i, 0);
                printf("BENCH-INODE %s %ju\n", files[i], (uintmax_t) st.st_ino);
            }
            for (unsigned t = 1; t <= TURNS; ++t) {
                char name[16]; path(name, sizeof name, t);
                check(!stat(name, &st) && S_ISDIR(st.st_mode) && (st.st_mode & 0777) == 0750, "verify namespace");
            }
            char extra[16]; path(extra, sizeof extra, TURNS + 1);
            check(lstat(extra, &st) < 0 && errno == ENOENT, "extra namespace entry");
            puts("BENCH-EXACT");
        }
        check(!close(guard), "close guard");
    } else {
        uint64_t sample[TURNS][5];
        for (int i = 0; i < 2; ++i) {
            struct stat st;
            check(!fstat(fd[i], &st) && st.st_size == WIDTH, "initial data size");
            get(fd[i], 1001 + i, 0);
            printf("BENCH-INODE %s %ju\n", files[i], (uintmax_t) st.st_ino);
        }
        fflush(stdout);
        uint64_t start = now();
        for (unsigned t = 1; t <= TURNS; ++t) {
            uint64_t begin = now();
            char name[16]; path(name, sizeof name, t);
            check(!mkdir(name, 0750), "create directory");
            uint64_t made = now();
            put(fd[0], 2000 + 2 * t, 0);
            uint64_t first = now();
            put(fd[1], 2001 + 2 * t, 0);
            uint64_t entering = now();
            check(!syncfs(dir), "application syncfs");
            uint64_t done = now();
            sample[t - 1][0] = begin;
            sample[t - 1][1] = made;
            sample[t - 1][2] = first;
            sample[t - 1][3] = entering;
            sample[t - 1][4] = done;
        }
        check(!close(fd[0]) && !close(fd[1]) && !close(dir), "settle descriptors");
        uint64_t closed = now();
        printf("BENCH-BOUNDS %" PRIu64 " %" PRIu64 "\n", start, closed);
        for (size_t i = 0; i < TURNS; ++i) {
            uint64_t *s = sample[i];
            printf("BENCH-TURN %zu %" PRIu64 " %" PRIu64 "\n", i + 1, s[4] - s[0], s[4] - s[3]);
            printf("CENSUS-TURN %zu %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
                   i + 1, s[0], s[1], s[2], s[3], s[4]);
        }
        return 0;
    }
    check(!close(fd[0]) && !close(fd[1]) && !close(dir), "close dataset descriptors");
    return 0;
}
