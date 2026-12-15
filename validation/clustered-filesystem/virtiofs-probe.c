/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define check(c) do { if (!(c)) { fprintf(stderr, "%s: %s\n", #c, strerror(errno)); exit(1); } } while (0)

static void checkpoint(const char *phase, const char *expected)
{
    char line[32];
    puts(phase);
    check(!fflush(stdout));
    check(fgets(line, sizeof(line), stdin) && !strcmp(line, expected));
}

static const char seed[] = "canonical filesystem seed contents";
static const char change[] = "persisted by virtiofs";

static void contents(int fd, char first)
{
    char want[640] = {0}, actual[641];
    const size_t initial = 13 * (sizeof(seed) - 1);
    for (size_t i = 0; i < 13; ++i)
        memcpy(want + i * (sizeof(seed) - 1), seed, sizeof(seed) - 1);
    memcpy(want, change, sizeof(change) - 1);
    want[0] = first;
    check(pread(fd, actual, sizeof(actual), 0) == (ssize_t)sizeof(want));
    check(!memcmp(actual, want, initial) && !memcmp(actual + initial, want + initial, sizeof(want) - initial));
}

int main(void)
{
    char byte;
    struct stat renamed;
    int fd = open("/mnt/source", O_RDWR);
    check(fd >= 0);
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    check(dir >= 0);
    check(pwrite(fd, change, sizeof(change) - 1, 0) == (ssize_t)(sizeof(change) - 1));
    check(!ftruncate(fd, 640) && !fsync(fd));
    check(!rename("/mnt/source", "/mnt/renamed") && !fsync(dir));
    check(!fstatat(dir, "renamed", &renamed, 0) && renamed.st_size == 640);
    check(fstatat(dir, "source", &renamed, 0) == -1 && errno == ENOENT);
    contents(fd, change[0]);
    char action[32];
    puts("clustered-virtiofs:committed");
    check(!fflush(stdout));
    check(fgets(action, sizeof(action), stdin));
    if (!strcmp(action, "recall\n")) {
        puts("clustered-virtiofs:old-writer-attempt");
        check(!fflush(stdout));
        errno = 0;
        check(pwrite(fd, "X", 1, 0) == -1 && (errno == EIO || errno == ENOTCONN));
        puts("clustered-virtiofs:old-writer-refused");
        check(!fflush(stdout));
        while (fgets(action, sizeof(action), stdin)) { }
        return 2;
    }
    if (!strcmp(action, "drop-reply-retry\n")) {
        check(pwrite(fd, "Q", 1, 0) == -1 && errno == EIO);
        checkpoint("clustered-virtiofs:unknown-edit", "retry\n");
        check(!fsync(fd));
        contents(fd, 'Q');
        checkpoint("clustered-virtiofs:exact-retry", "detach\n");
        check(!close(fd) && !close(dir));
        return 0;
    }
    if (!strcmp(action, "drop-reply\n")) {
        check(pwrite(fd, "Q", 1, 0) == -1 && errno == EIO);
        puts("clustered-virtiofs:unknown-edit");
        check(!fflush(stdout));
        /* Hold the file and mount until the supervisor kills QEMU. Do not
           ask fsync to settle the pending edit. */
        while (fgets(action, sizeof(action), stdin)) { }
        return 2;
    }
    check(!strcmp(action, "minority\n"));
    check(pread(fd, &byte, 1, 0) == -1 && errno == EIO);
    /* Do not issue an ambiguous edit here. A separate lost-reply gate must
       prove that the attachment with an unknown write cannot hand back. */
    check(fsync(fd) == -1 && errno == EIO);
    check(fstatat(dir, "never-cached", &renamed, 0) == -1 && errno == EIO);
    checkpoint("clustered-virtiofs:minority-refused", "majority\n");
    contents(fd, change[0]);
    check(!fsync(fd) && !close(fd) && !close(dir));
    puts("clustered-virtiofs:recovered");
    return 0;
}
