// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <sys/xattr.h>
#include <time.h>
#include <unistd.h>

enum { COUNT = 32, WIDTH = 128 << 10, PAGE = 4096, READER = 20001, DENIED = 20002 };
static unsigned char expected[COUNT][WIDTH], actual[WIDTH];
static const unsigned char named_acl[] = {
    2, 0, 0, 0, 1, 0, 6, 0, 255, 255, 255, 255, 2, 0, 4, 0, 33, 78, 0, 0,
    4, 0, 0, 0, 255, 255, 255, 255, 16, 0, 4, 0, 255, 255, 255, 255,
    32, 0, 0, 0, 255, 255, 255, 255,
};
static const char acl[] = "system.posix_acl_access";

static void check(int ok, const char *why)
{
    if (!ok) {
        fprintf(stderr, "%s (errno=%d: %s)\n", why, errno, strerror(errno));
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

static void full_read(const char *path, unsigned index, int eof)
{
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    check(fd >= 0, path);
    check(read(fd, actual, WIDTH) == WIDTH, "read exact length");
    if (eof) {
        unsigned char byte;
        check(read(fd, &byte, 1) == 0, "verify EOF");
    }
    check(!close(fd), "close");
    check(!memcmp(actual, expected[index], WIDTH), "compare expected bytes");
}

static void credentials(uid_t uid, int allowed)
{
    pid_t pid = fork();
    check(pid >= 0, "fork credential probe");
    if (!pid) {
        check(!setgroups(0, NULL) && !setgid(uid) && !setuid(uid), "drop credentials");
        if (allowed) {
            full_read("entry-0", 0, 1);
        } else {
            int fd = open("entry-0", O_RDONLY | O_CLOEXEC);
            check(fd == -1 && errno == EACCES, "exclude caller with warmed pages");
        }
        _exit(0);
    }
    int status;
    check(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && !WEXITSTATUS(status),
          "credential probe status");
}

static unsigned resident(int fd)
{
    unsigned char vec[WIDTH / PAGE];
    void *view = mmap(NULL, WIDTH, PROT_READ, MAP_SHARED, fd, 0);
    check(view != MAP_FAILED, "mmap for mincore");
    check(!mincore(view, WIDTH, vec) && !munmap(view, WIDTH), "mincore/unmap");
    unsigned count = 0;
    for (unsigned i = 0; i < sizeof(vec); ++i)
        count += vec[i] & 1;
    return count;
}

int main(int argc, char **argv)
{
    char path[16];
    check(argc >= 2 && argc <= 4, "usage: probe now | MODE DIRECTORY [ORDER]");
    if (!strcmp(argv[1], "now")) {
        printf("%" PRIu64 "\n", now());
        return 0;
    }
    check(argc >= 3, "mount path");
    if (!strcmp(argv[1], "held") || !strcmp(argv[1], "released")) {
        int fd = open(argv[2], O_RDWR | O_CLOEXEC);
        if (!strcmp(argv[1], "held"))
            check(fd == -1 && errno == EBUSY, "reject live raw write open");
        else
            check(fd >= 0 && !close(fd), "release exclusive member custody");
        return 0;
    }
    FILE *fixture = fopen("/fixture", "rb");
    check(fixture && fread(expected, WIDTH, COUNT, fixture) == COUNT &&
          fgetc(fixture) == EOF && !ferror(fixture) && !fclose(fixture), "load fixture");
    check(!chdir(argv[2]), "enter mount");
    int acl_seed = !strcmp(argv[1], "seed-acl");
    if (acl_seed || !strcmp(argv[1], "seed")) {
        for (unsigned i = 0; i < COUNT; ++i) {
            name(path, i);
            int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0644);
            check(fd >= 0, "create file");
            check(write(fd, expected[i], WIDTH) == WIDTH, "write fixture");
            if (!i) {
                check(!fchmod(fd, 0600), "remove ordinary group permission");
                if (acl_seed)
                    check(!fsetxattr(fd, acl, named_acl, sizeof(named_acl), 0), "set named ACL");
                else
                    check(!fchown(fd, READER, 0), "set restricted file owner");
            }
            check(!fsync(fd) && !close(fd), "sync fixture");
        }
        return 0;
    }
    struct statvfs vfs;
    check(!statvfs(".", &vfs) && (vfs.f_flag & ST_RDONLY), "mount is read-only");
    if (!strcmp(argv[1], "authority-acl")) {
        unsigned char value[sizeof(named_acl)];
        check(getxattr("entry-0", acl, value, sizeof(value)) == sizeof(value) &&
              !memcmp(value, named_acl, sizeof(value)), "named ACL bytes");
        credentials(READER, 1);
        credentials(DENIED, 0);
        return 0;
    }
    int native = !strcmp(argv[1], "authority-native");
    if (native || !strcmp(argv[1], "authority-fuse")) {
        credentials(READER, 1);
        credentials(DENIED, 0);
        credentials(READER, 1);
        int fd = open("entry-0", O_WRONLY | O_CLOEXEC);
        check(fd == -1 && errno == EROFS, "reject write open");
        fd = open("entry-0", O_RDONLY | O_CLOEXEC);
        check(fd >= 0, "open before targeted discard");
        if (native) {
            // The ordinary native carrier buffers reads but does not support mmap.
            void *view = mmap(NULL, WIDTH, PROT_READ, MAP_SHARED, fd, 0);
            check(view == MAP_FAILED && errno == ENODEV, "ordinary native mmap refusal");
        } else {
            check(resident(fd) == WIDTH / PAGE, "resident before targeted discard");
        }
        check(!posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED), "advise discard of clean file pages");
        if (!native)
            check(!resident(fd), "discard reached FUSE page cache");
        check(!close(fd), "close after targeted advice");
        credentials(READER, 1);
        credentials(DENIED, 0);
        return 0;
    }
    if (!strcmp(argv[1], "eof")) {
        for (unsigned i = 0; i < COUNT; ++i) {
            name(path, i);
            full_read(path, i, 1);
        }
        return 0;
    }
    int warm = !strcmp(argv[1], "warm");
    check(warm || !strcmp(argv[1], "cold"), "unknown probe mode");
    check(argc == 4 && strlen(argv[3]) == COUNT, "workload order width");
    unsigned order[COUNT], seen = 0;
    const char digits[] = "0123456789abcdefghijklmnopqrstuv";
    for (unsigned i = 0; i < COUNT; ++i) {
        const char *position = strchr(digits, argv[3][i]);
        check(position && !(seen & (UINT32_C(1) << (position - digits))), "order is a permutation");
        order[i] = position - digits;
        seen |= UINT32_C(1) << order[i];
    }
    uint64_t durations[COUNT * 4];
    unsigned count = 0;
    uint64_t start = now();
    for (unsigned pass = 0; pass < (warm ? 4u : 1u); ++pass) {
        for (unsigned j = 0; j < COUNT; ++j) {
            name(path, order[j]);
            uint64_t begin = now();
            int fd = open(path, O_RDONLY | O_CLOEXEC);
            check(fd >= 0, path);
            check(read(fd, actual, WIDTH) == WIDTH, "read exact fixture length");
            if (!warm) {
                unsigned char byte;
                check(!read(fd, &byte, 1), "verify cold EOF");
            }
            check(!close(fd), "close timed file");
            durations[count++] = now() - begin;
            check(!memcmp(actual, expected[order[j]], WIDTH), "verify timed bytes");
        }
    }
    uint64_t elapsed = now() - start;
    printf("PROBE %s %" PRIu64, argv[1], elapsed);
    for (unsigned i = 0; i < count; ++i)
        printf(" %" PRIu64, durations[i]);
    puts("");
    for (unsigned i = 0; i < COUNT; ++i) {
        struct stat st;
        name(path, i);
        check(!stat(path, &st) && st.st_size == WIDTH && st.st_nlink == 1 &&
              st.st_uid == (i ? 0 : READER) && st.st_gid == 0 &&
              (st.st_mode & 0777) == (i ? 0644 : 0600),
              "fixture metadata");
        printf("FILE %u %" PRIuMAX "\n", i, (uintmax_t)st.st_ino);
    }
    return 0;
}
