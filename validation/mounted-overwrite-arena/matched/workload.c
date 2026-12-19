/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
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
#define FILES 4u
static const char *files[FILES] = {"alpha", "beta", "delta", "gamma"};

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

static void data(unsigned char *out, unsigned turn, unsigned file)
{
    if (!turn) { memset(out, 'A' + file, WIDTH); return; }
    uint32_t v = turn * FILES + file;
    for (size_t i = 0; i < WIDTH; i++) {
        v ^= v << 13;
        v ^= v >> 17;
        v ^= v << 5;
        out[i] = v >> 24;
    }
}

static void leaf(char out[256], unsigned turn)
{
    memset(out, 'd', 252);
    check(snprintf(out + 252, 4, "%03u", turn) == 3, "child name");
}

static void verify(const char *path, unsigned turns, unsigned active)
{
    DIR *dir = opendir(path);
    check(dir != NULL, "open directory for verification");
    int root = dirfd(dir);
    for (unsigned i = 0; i < FILES; i++) {
        int fd = openat(root, files[i], O_RDONLY | O_CLOEXEC);
        struct stat st;
        check(fd >= 0 && !fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size == WIDTH, "exact file size");
        data(body, i < active ? turns : 0, i);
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
    check(!errno && entries == turns + FILES, "exact directory contents");
    check(!closedir(dir), "close verified directory");
    puts("BENCH-EXACT");
}

struct job {
    int fd;
    unsigned index, turns, retries[TURNS];
    pthread_barrier_t *ready, *done;
};

static void arrive(pthread_barrier_t *barrier)
{
    int status = pthread_barrier_wait(barrier);
    check(status == 0 || status == PTHREAD_BARRIER_SERIAL_THREAD, "workload barrier");
}

static void *writer(void *arg)
{
    struct job *job = arg;
    _Alignas(4096) unsigned char bytes[WIDTH];
    for (unsigned t = 0; t < job->turns; t++) {
        data(bytes, t + 1, job->index);
        arrive(job->ready);
        uint64_t deadline = now() + UINT64_C(10000000000);
        for (;;) {
            ssize_t n = pwrite(job->fd, bytes, WIDTH, 0);
            if (n == WIDTH) break;
            check(n < 0 && errno == EAGAIN && now() < deadline, "overwrite turn");
            job->retries[t]++;
            struct timespec delay = { .tv_nsec = 250000 };
            check(!nanosleep(&delay, NULL), "pressure retry");
        }
        arrive(job->done);
    }
    return NULL;
}

int main(int argc, char **argv)
{
    check(argc == 5, "workload MODE PATH NUMBER ACTIVE_OR_BYTE");
    const char *mode = argv[1], *path = argv[2];
    int byte_arg = !strcmp(mode, "grain") || !strcmp(mode, "check-fill");
    unsigned active = 0, byte = 0;
    if (byte_arg) {
        char *end;
        unsigned long parsed = strtoul(argv[4], &end, 16);
        check(strlen(argv[4]) == 2 && !*end && parsed <= 255, "trim expected byte");
        byte = (unsigned)parsed;
    } else {
        check(!strcmp(argv[4], "1") || !strcmp(argv[4], "4"), "file count");
        active = (unsigned)(argv[4][0] - '0');
    }
    char *end;
    unsigned long count = strtoul(argv[3], &end, 10);
    check(end != argv[3] && !*end && count <= TURNS, "turn count");
    unsigned turns = (unsigned)count;
    if (!strcmp(mode, "sync")) {
        int dir = open(path, O_RDONLY | O_DIRECTORY);
        check(dir >= 0 && !syncfs(dir) && !close(dir), "successor syncfs");
        return 0;
    }
    if (!strcmp(mode, "put") || !strcmp(mode, "busy") || !strcmp(mode, "read-busy")) {
        int fd = open(path, !strcmp(mode, "read-busy") ? O_RDONLY : O_RDWR);
        check(fd >= 0, "open successor probe");
        memset(body, (int)turns + 0x80 + (active == 4 ? 0x30 : 0), WIDTH);
        ssize_t result = !strcmp(mode, "read-busy") ? pread(fd, got, WIDTH, 0) : pwrite(fd, body, WIDTH, 0);
        if (!strcmp(mode, "put")) check(result == WIDTH, "write successor probe");
        else check(result < 0 && errno == EAGAIN, "refuse blocked probe");
        check(!close(fd), "close successor probe");
        return 0;
    }
    if (!strcmp(mode, "grain")) {
        int fd = open(path, O_RDONLY | O_NOFOLLOW);
        struct stat st;
        off_t offset = (65 << 20) + (off_t)turns * WIDTH;
        check(fd >= 0 && !fstat(fd, &st) && S_ISREG(st.st_mode) && offset + WIDTH < st.st_size, "trim member grain");
        memset(body, (int)byte, WIDTH);
        check(pread(fd, got, WIDTH, offset) == WIDTH && !memcmp(got, body, WIDTH), "trim exact grain bytes");
        printf("BENCH-GRAIN %u %s %jd\n", turns, argv[4], (intmax_t)st.st_blocks);
        return close(fd) ? 2 : 0;
    }
    if (!strcmp(mode, "check-fill")) {
        int fd = open(path, O_RDONLY);
        memset(body, (int)byte, WIDTH);
        check(fd >= 0 && pread(fd, got, WIDTH, 0) == WIDTH && !memcmp(got, body, WIDTH), "trim exact mounted bytes");
        return close(fd) ? 2 : 0;
    }
    if (!strcmp(mode, "verify-successor")) {
        for (unsigned i = 0; i < FILES; i++) {
            char name[4096];
            check(snprintf(name, sizeof name, "%s/%s", path, files[i]) < (int)sizeof name, "probe name");
            int fd = open(name, O_RDONLY);
            unsigned expected = i == 0 && (turns & 1) ? 0x91 : i == 1 && (turns & 2) ? 0xb7 : 'A' + i;
            memset(body, (int)expected, WIDTH);
            check(fd >= 0 && pread(fd, got, WIDTH, 0) == WIDTH && !memcmp(got, body, WIDTH) && !close(fd), "exact successor probe bytes");
        }
        puts("BENCH-EXACT");
        return 0;
    }
    if (!strcmp(mode, "verify")) { verify(path, turns, active); return 0; }
    if (!strcmp(mode, "retained") || !strcmp(mode, "selector") || !strcmp(mode, "allocate") || !strcmp(mode, "copies")) {
        int fd = open(path, !strcmp(mode, "allocate") ? O_RDWR | O_NOFOLLOW : O_RDONLY | O_NOFOLLOW);
        struct stat st;
        check(fd >= 0 && !fstat(fd, &st) && S_ISREG(st.st_mode) && st.st_size > (65 << 20) + FILES * WIDTH, "exact regular arena member");
        if (!strcmp(mode, "allocate")) {
            check(!posix_fallocate(fd, 0, st.st_size) && !fsync(fd), "allocate arena backing extents");
        } else if (!strcmp(mode, "retained")) {
            for (unsigned i = 0; i < FILES; i++) {
                data(body, 0, i);
                check(pread(fd, got, WIDTH, (65 << 20) + WIDTH * i) == WIDTH && !memcmp(got, body, WIDTH), "retained seed bytes");
            }
            puts("BENCH-RETAINED");
        } else {
            unsigned char copies[3][4096];
            uint64_t generations[3] = {0};
            for (unsigned i = 0; i < 3; i++) {
                check(pread(fd, copies[i], sizeof copies[i], 282624 + i * sizeof copies[i]) == sizeof copies[i]
                      && !memcmp(copies[i], "TIDERNG1", 8), "read exact arena selector frame");
                for (unsigned b = 0; b < 8; b++) generations[i] |= (uint64_t)copies[i][40 + b] << (8 * b);
                check(generations[i] > 0, "selector generation");
            }
            if (!strcmp(mode, "copies")) {
                printf("BENCH-COPIES %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
                       generations[0], generations[1], generations[2]);
            } else {
                check(!memcmp(copies[0], copies[1], sizeof copies[0]) && !memcmp(copies[0], copies[2], sizeof copies[0]),
                      "all arena selectors agree");
                printf("%" PRIu64 "\n", generations[0]);
            }
        }
        check(!close(fd), "close arena member");
        return 0;
    }
    int seed = !strcmp(mode, "seed");
    check(seed || (!strcmp(mode, "bench") && turns), "workload mode");
    int root = open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    check(root >= 0, "open workload directory");
    struct job jobs[FILES] = {0};
    pthread_t workers[FILES];
    pthread_barrier_t ready, done;
    check(!pthread_barrier_init(&ready, NULL, active + 1) &&
          !pthread_barrier_init(&done, NULL, active + 1), "init workload barriers");
    for (unsigned i = 0; i < (seed ? FILES : active); i++) {
        int fd = openat(root, files[i], O_RDWR | O_CLOEXEC | (seed ? O_CREAT | O_EXCL : 0), 0644);
        check(fd >= 0, "open workload file");
        jobs[i] = (struct job){ .fd = fd, .index = i, .turns = turns, .ready = &ready, .done = &done };
        if (seed) {
            data(body, 0, i);
            check(pwrite(fd, body, WIDTH, 0) == WIDTH, "seed body");
        } else {
            check(!pthread_create(&workers[i], NULL, writer, &jobs[i]), "start workload writer");
        }
    }
    uint64_t samples[TURNS][5];
    uint64_t started = now();
    for (unsigned t = 0; !seed && t < turns; t++) {
        char name[256];
        leaf(name, t + 1);
        uint64_t start = now();
        check(!mkdirat(root, name, 0750), "mkdir turn");
        uint64_t made = now();
        arrive(&ready);
        arrive(&done);
        uint64_t before = now();
        check(!syncfs(root), "syncfs turn");
        uint64_t after = now();
        samples[t][0] = after - start;
        samples[t][1] = made - start;
        samples[t][2] = before - made;
        samples[t][3] = after - before;
        samples[t][4] = after;
    }
    if (seed) check(!syncfs(root), "seed syncfs");
    for (unsigned i = 0; i < (seed ? FILES : active); i++) {
        if (!seed) check(!pthread_join(workers[i], NULL), "join workload writer");
        check(!close(jobs[i].fd), "close workload file");
    }
    check(!pthread_barrier_destroy(&ready) && !pthread_barrier_destroy(&done), "destroy workload barriers");
    check(!close(root), "close workload directory");
    uint64_t closed = now();
    if (!seed) {
        printf("BENCH-BOUNDS %" PRIu64 " %" PRIu64 "\n", started, closed);
        unsigned retries = 0;
        for (unsigned t = 0; t < turns; t++) {
            printf("BENCH-TURN %u", t + 1);
            for (unsigned i = 0; i < 5; i++) printf(" %" PRIu64, samples[t][i]);
            puts("");
            for (unsigned i = 0; i < active; i++) retries += jobs[i].retries[t];
        }
        printf("BENCH-RETRIES %u\n", retries);
    }
    return 0;
}
