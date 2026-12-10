/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define FILES 12u
#define BYTES 4032u
#define ROUNDS 8u
#define WRITES (FILES * ROUNDS)

static void pattern(unsigned file, unsigned version, unsigned char buf[BYTES])
{
    uint32_t state = UINT32_C(0xac127ccb) ^ ((file + 1u) << 16) ^ version;

    for (unsigned i = 0; i < BYTES; i++) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        buf[i] = (unsigned char)state;
    }
}

static uint64_t now(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) {
        perror("clock_gettime");
        exit(1);
    }
    return (uint64_t)ts.tv_sec * UINT64_C(1000000000) + (uint64_t)ts.tv_nsec;
}

static int cmp(const void *p, const void *q)
{
    uint64_t a = *(const uint64_t *)p, b = *(const uint64_t *)q;
    return (a > b) - (a < b);
}

static void diskstats(const char *label)
{
    char line[256];
    FILE *f = fopen("/sys/block/vda/stat", "r");
    if (!f || !fgets(line, sizeof(line), f) || !strchr(line, '\n') || fclose(f)) {
        fputs("cannot read lower disk stats\n", stderr);
        exit(1);
    }
    printf("NFW:lower-%s %s", label, line);
}

static int run(char **cmd)
{
    int status;
    pid_t pid = fork();
    if (pid < 0)
        return 1;
    if (pid == 0) {
        execvp(cmd[0], cmd);
        perror(cmd[0]);
        _exit(127);
    }
    return waitpid(pid, &status, 0) != pid || !WIFEXITED(status) || WEXITSTATUS(status);
}

static int timed(const char *label, char **cmd)
{
    char tag[32];
    uint64_t start;

    snprintf(tag, sizeof(tag), "%s-before", label);
    diskstats(tag);
    if (fflush(stdout))
        return 1;
    start = now();
    if (run(cmd))
        return 1;
    printf("NFW:%s-ns=%llu\n", label, (unsigned long long)(now() - start));
    snprintf(tag, sizeof(tag), "%s-after", label);
    diskstats(tag);
    return 0;
}

int main(int argc, char **argv)
{
    unsigned char buf[BYTES], expected[BYTES];
    uint64_t durations[WRITES], start, elapsed;
    char name[16];
    int fd[FILES], dir, seed, verify;

    if (argc >= 3 && !strcmp(argv[1], "create"))
        return timed("setup", argv + 2);
    if (argc >= 3 && !strcmp(argv[1], "prepare"))
        return timed("prepare", argv + 2);
    if (argc < 3 || (argc > 3 && strcmp(argv[1], "overwrite")))
        return 2;
    seed = !strcmp(argv[1], "seed");
    verify = !strcmp(argv[1], "verify");
    if (!seed && !verify && strcmp(argv[1], "overwrite"))
        return 2;
    dir = open(argv[2], O_RDONLY | O_DIRECTORY);
    if (dir < 0)
        goto fail;
    for (unsigned i = 0; i < FILES; i++) {
        snprintf(name, sizeof(name), "file-%02u", i);
        fd[i] = openat(dir, name, verify ? O_RDONLY : O_WRONLY | (seed ? O_CREAT | O_EXCL : 0), 0600);
        if (fd[i] < 0)
            goto fail;
        if (verify) {
            pattern(i, ROUNDS + 1u, expected);
            if (read(fd[i], buf, BYTES) != BYTES || memcmp(buf, expected, BYTES) ||
                read(fd[i], buf, 1) != 0) {
                fprintf(stderr, "wrong bytes or length: %s\n", name);
                return 1;
            }
        } else {
            pattern(i, seed ? 0u : 1u, buf);
            if (pwrite(fd[i], buf, BYTES, 0) != BYTES || fsync(fd[i]))
                goto fail;
        }
    }
    if (seed && fsync(dir))
        goto fail;
    if (!seed && !verify) {
        diskstats("before");
        start = now();
        for (unsigned i = 0; i < WRITES; i++) {
            unsigned file = i % FILES;
            pattern(file, 2u + i / FILES, buf);
            uint64_t one = now();
            if (pwrite(fd[file], buf, BYTES, 0) != BYTES || fsync(fd[file]))
                goto fail;
            durations[i] = now() - one;
        }
        elapsed = now() - start;
        diskstats("after");
        if (argc > 3) {
            uint64_t drain_start = now(), drained;
            if (run(argv + 3))
                return 1;
            drained = now();
            diskstats("drained");
            printf("NFW:drain-ns=%llu whole-ns=%llu\n",
                   (unsigned long long)(drained - drain_start),
                   (unsigned long long)(drained - start));
        }
        qsort(durations, WRITES, sizeof(durations[0]), cmp);
        printf("NFW:elapsed-ns=%llu p95-ns=%llu writes=%u bytes=%u\n",
               (unsigned long long)elapsed,
               (unsigned long long)durations[(95u * WRITES + 99u) / 100u - 1u],
               WRITES, WRITES * BYTES);
    }
    for (unsigned i = 0; i < FILES; i++)
        if (close(fd[i]))
            goto fail;
    if (close(dir))
        goto fail;
    return 0;
fail:
    perror("native overwrite workload");
    return 1;
}
