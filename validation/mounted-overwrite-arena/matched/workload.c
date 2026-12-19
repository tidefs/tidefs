/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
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

#define WIDTH (128u * 1024u)
#define TURNS 64u
static _Alignas(4096) unsigned char body[WIDTH], got[WIDTH];
static const char *files[] = {"alpha", "beta"};

static void check(int ok, const char *why)
{
    if (!ok) { fprintf(stderr, "%s (errno=%d: %s)\n", why, errno, strerror(errno)); exit(1); }
}

static uint64_t now(void)
{
    struct timespec ts;
    check(!clock_gettime(CLOCK_MONOTONIC, &ts), "clock");
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static void data(unsigned turn, unsigned file)
{
    if (!turn) { memset(body, 'A' + file, sizeof body); return; }
    uint32_t v = turn * 2 + file;
    for (size_t i = 0; i < sizeof body; i++) {
        v ^= v << 13;
        v ^= v >> 17;
        v ^= v << 5;
        body[i] = v >> 24;
    }
}

static void leaf(char out[256], unsigned turn)
{
    memset(out, 'd', 252);
    check(snprintf(out + 252, 4, "%03u", turn) == 3, "child name");
}

static void verify(const char *path, unsigned turns)
{
    DIR *dir = opendir(path);
    check(dir != NULL, "open directory for verification");
    int root = dirfd(dir);
    for (unsigned i = 0; i < 2; i++) {
        int fd = openat(root, files[i], O_RDONLY | O_CLOEXEC);
        struct stat st;
        check(fd >= 0 && !fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size == WIDTH, "exact file size");
        data(turns, i);
        check(pread(fd, got, sizeof got, 0) == sizeof got && !memcmp(got, body, sizeof got), "exact file bytes");
        check(!close(fd), "close verified file");
    }
    for (unsigned i = 1; i <= turns; i++) {
        char name[256];
        struct stat st;
        leaf(name, i);
        check(!fstatat(root, name, &st, AT_SYMLINK_NOFOLLOW) && S_ISDIR(st.st_mode)
              && (st.st_mode & 0777) == 0750, "exact child and mode");
    }
    unsigned entries = 0;
    struct dirent *entry;
    errno = 0;
    while ((entry = readdir(dir))) {
        if (strcmp(entry->d_name, ".") && strcmp(entry->d_name, "..")) entries++;
    }
    check(!errno && entries == turns + 2, "exact directory contents");
    check(!closedir(dir), "close verified directory");
    puts("BENCH-EXACT");
}

int main(int argc, char **argv)
{
    check(argc == 4, "workload {seed|bench|verify|allocate|selector|retained} PATH TURNS");
    const char *mode = argv[1], *path = argv[2];
    char *end;
    unsigned long count = strtoul(argv[3], &end, 10);
    check(end != argv[3] && !*end && count <= TURNS, "turn count");
    unsigned turns = (unsigned)count;
    if (!strcmp(mode, "verify")) { verify(path, turns); return 0; }
    if (!strcmp(mode, "retained") || !strcmp(mode, "selector") || !strcmp(mode, "allocate")) {
        int fd = open(path, !strcmp(mode, "allocate") ? O_RDWR | O_NOFOLLOW : O_RDONLY | O_NOFOLLOW);
        struct stat st;
        check(fd >= 0 && !fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size > (65 << 20) + 2 * WIDTH, "exact regular arena member");
        if (!strcmp(mode, "allocate")) {
            check(!posix_fallocate(fd, 0, st.st_size) && !fsync(fd), "allocate arena backing extents");
        } else if (!strcmp(mode, "retained")) {
            for (unsigned i = 0; i < 2; i++) {
                data(0, i);
                check(pread(fd, got, WIDTH, (65 << 20) + WIDTH * i) == WIDTH && !memcmp(got, body, WIDTH), "retained seed bytes");
            }
            puts("BENCH-RETAINED");
        } else {
            unsigned char copy[4096];
            check(pread(fd, copy, sizeof copy, 282624) == sizeof copy, "read first arena normal");
            for (unsigned i = 1; i < 3; i++) {
                check(pread(fd, got, sizeof copy, 282624 + i * sizeof copy) == sizeof copy
                      && !memcmp(copy, got, sizeof copy), "all arena selectors agree");
            }
            uint64_t generation = 0;
            for (unsigned i = 0; i < 8; i++) generation |= (uint64_t)copy[40 + i] << (8 * i);
            check(generation > 0, "selector generation");
            printf("%" PRIu64 "\n", generation);
        }
        check(!close(fd), "close arena member");
        return 0;
    }
    int seed = !strcmp(mode, "seed");
    check(seed || (!strcmp(mode, "bench") && turns), "workload mode");
    int root = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    check(root >= 0, "open workload directory");
    int file[2];
    for (unsigned i = 0; i < 2; i++) {
        file[i] = openat(root, files[i], O_RDWR | O_CLOEXEC | (seed ? O_CREAT | O_EXCL : 0), 0644);
        check(file[i] >= 0, "open workload file");
        if (seed) {
            data(0, i);
            check(pwrite(file[i], body, WIDTH, 0) == WIDTH, "seed body");
        }
    }
    uint64_t samples[TURNS][6];
    uint64_t started = now();
    for (unsigned t = 0; !seed && t < turns; t++) {
        char name[256];
        leaf(name, t + 1);
        uint64_t start = now();
        check(!mkdirat(root, name, 0750), "mkdir turn");
        samples[t][1] = now() - start;
        for (unsigned i = 0; i < 2; i++) {
            data(t + 1, i);
            uint64_t before = now();
            check(pwrite(file[i], body, WIDTH, 0) == WIDTH, "overwrite turn");
            samples[t][i + 2] = now() - before;
        }
        uint64_t before = now();
        check(!syncfs(root), "syncfs turn");
        uint64_t after = now();
        samples[t][0] = after - start;
        samples[t][4] = after - before;
        samples[t][5] = after;
    }
    if (seed) check(!syncfs(root), "seed syncfs");
    for (unsigned i = 0; i < 2; i++) check(!close(file[i]), "close workload file");
    check(!close(root), "close workload directory");
    uint64_t closed = now();
    if (!seed) {
        printf("BENCH-BOUNDS %" PRIu64 " %" PRIu64 "\n", started, closed);
        for (unsigned t = 0; t < turns; t++) {
            printf("BENCH-TURN %u", t + 1);
            for (unsigned i = 0; i < 6; i++) printf(" %" PRIu64, samples[t][i]);
            puts("");
        }
    }
    return 0;
}
