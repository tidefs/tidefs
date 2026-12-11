// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define GUARDS 13
#define ROWS (GUARDS + 3)
#define SAMPLES 96

struct dirent64 {
    uint64_t ino;
    int64_t offset;
    unsigned short len;
    unsigned char type;
    char name[];
};

static void die(const char *what)
{
    perror(what);
    exit(1);
}

static void require(int ok, const char *what)
{
    if (!ok) {
        fprintf(stderr, "%s\n", what);
        exit(1);
    }
}

static uint64_t now(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) die("clock_gettime");
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

static void cpu(uint64_t *total, uint64_t *steal)
{
    FILE *f = fopen("/proc/stat", "r");
    uint64_t t[8];
    if (!f) die("/proc/stat");
    int n = fscanf(f, "cpu %" SCNu64 " %" SCNu64 " %" SCNu64 " %" SCNu64
                   " %" SCNu64 " %" SCNu64 " %" SCNu64 " %" SCNu64,
                   &t[0], &t[1], &t[2], &t[3], &t[4], &t[5], &t[6], &t[7]);
    fclose(f);
    require(n == 8, "missing CPU counters");
    *total = t[0] + t[1] + t[2] + t[3] + t[4] + t[5] + t[6] + t[7];
    *steal = t[7];
}

static int cmp(const void *a, const void *b)
{
    uint64_t left = *(const uint64_t *)a, right = *(const uint64_t *)b;
    return (left > right) - (left < right);
}

static void sample(const char *path, char names[ROWS][251], const ino_t ino[ROWS])
{
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (fd < 0) die("open directory");
    unsigned int seen = 0;
    uint64_t packed[512];
    for (;;) {
        long n = syscall(SYS_getdents64, fd, packed, sizeof(packed));
        if (n < 0) die("getdents64");
        if (!n) break;
        for (size_t pos = 0; pos < (size_t)n;) {
            size_t head = offsetof(struct dirent64, name);
            require((size_t)n - pos > head, "truncated record");
            // memcpy avoids aliasing the read buffer as a struct.
            struct dirent64 row;
            const char *bytes = (const char *)packed + pos;
            memcpy(&row, bytes, head);
            require(row.len > head && row.len <= (size_t)n - pos, "invalid record length");
            const char *name = bytes + head;
            require(memchr(name, '\0', row.len - head) != NULL, "unterminated name");
            size_t i = 0;
            while (i < ROWS && strcmp(name, names[i])) ++i;
            require(i < ROWS && !(seen & (1u << i)), "unexpected or repeated entry");
            // In a mounted FUSE root, '..' can refer to the in-filesystem
            // root even though fstatat crosses the mount to the parent.
            require(i == ROWS - 1 || row.ino == ino[i], "incorrect directory inode");
            seen |= 1u << i;
            pos += row.len;
        }
    }
    if (close(fd)) die("close directory");
    require(seen == (1u << ROWS) - 1, "missing directory entry");
}

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    char names[ROWS][251] = {0};
    ino_t ino[ROWS];
    for (unsigned int i = 0; i < GUARDS; ++i) {
        require(snprintf(names[i], sizeof(names[i]), "g%02u-", i) == 4, "bad guard name");
        memset(names[i] + 4, 'x', 246);
    }
    strcpy(names[GUARDS], "source");
    strcpy(names[GUARDS + 1], ".");
    strcpy(names[GUARDS + 2], "..");
    int anchor = open(argv[1], O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    if (anchor < 0) die("open anchor");
    for (size_t i = 0; i < ROWS; ++i) {
        struct stat st;
        if (fstatat(anchor, names[i], &st, AT_SYMLINK_NOFOLLOW)) die("stat expected row");
        ino[i] = st.st_ino;
    }
    for (int i = 0; i < 8; ++i) sample(argv[1], names, ino);
    uint64_t samples[SAMPLES], t0, t1, s0, s1;
    cpu(&t0, &s0);
    uint64_t begin = now();
    for (int i = 0; i < SAMPLES; ++i) {
        uint64_t start = now();
        sample(argv[1], names, ino);
        samples[i] = now() - start;
    }
    uint64_t elapsed = now() - begin;
    cpu(&t1, &s1);
    if (close(anchor)) die("close anchor");
    qsort(samples, SAMPLES, sizeof(samples[0]), cmp);
    double steal = t1 > t0 ? 100.0 * (double)(s1 - s0) / (double)(t1 - t0) : -1;
    printf("directory: exact=%d elapsed_ns=%" PRIu64 " ops/s=%.3f p50_ms=%.6f p95_ms=%.6f steal=%.3f%%\n",
           SAMPLES, elapsed, SAMPLES * 1e9 / (double)elapsed,
           samples[(50 * SAMPLES + 99) / 100 - 1] / 1e6,
           samples[(95 * SAMPLES + 99) / 100 - 1] / 1e6, steal);
    return 0;
}
