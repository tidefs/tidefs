/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define REQUIRE(expr) do { \
    if (!(expr)) { fprintf(stderr, "%s at line %d (errno=%d: %s)\n", \
            #expr, __LINE__, errno, strerror(errno)); exit(1); } \
} while (0)

static void content(int fd, const char *want)
{
    char data[32];
    ssize_t n = pread(fd, data, sizeof(data), 0);
    REQUIRE(n == (ssize_t)strlen(want));
    REQUIRE(!memcmp(data, want, n));
}

int main(int argc, char **argv)
{
    static const char old[] = "ordinary named filesystem\n";
    static const char first[] = "ordinary fresh filesystem\n";
    static const char new[] = "Ordinary frZYh FSlesystem\n";
    int fd, buffered;

    REQUIRE(argc == 3);
    buffered = open(argv[2], O_RDONLY | O_CLOEXEC);
    REQUIRE(buffered >= 0);
    if (!strcmp(argv[1], "whole")) {
        static const char final[] = "Ordinary native committed\n";
        REQUIRE(sizeof(first) == sizeof(old) && sizeof(final) == sizeof(old));
        content(buffered, old);
        fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        REQUIRE(pwrite(fd, first, sizeof(first) - 1, 0) == sizeof(first) - 1);
        REQUIRE(pwrite(fd, final, sizeof(final) - 1, 0) == sizeof(final) - 1);
        REQUIRE(fdatasync(fd) == 0);
        content(buffered, final);
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "repairwrite") || !strcmp(argv[1], "repaircheck")) {
        if (!strcmp(argv[1], "repairwrite")) {
            content(buffered, "Ordinary native committed\n");
            fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
            REQUIRE(fd >= 0);
            REQUIRE(pwrite(fd, "!", 1, 24) == 1);
            REQUIRE(fdatasync(fd) == 0);
            REQUIRE(close(fd) == 0);
        }
        content(buffered, "Ordinary native committe!\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "partnext") || !strcmp(argv[1], "partcheck")) {
        if (!strcmp(argv[1], "partnext")) {
            content(buffered, new);
            fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
            REQUIRE(fd >= 0);
            REQUIRE(pwrite(fd, "!", 1, 24) == 1);
            REQUIRE(fdatasync(fd) == 0);
            REQUIRE(close(fd) == 0);
        }
        content(buffered, "Ordinary frZYh FSlesyste!\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "wholecheck")) {
        content(buffered, "Ordinary native committed\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "check")) {
        content(buffered, new);
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "first")) {
        content(buffered, first);
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "checkzero") || !strcmp(argv[1], "checkone")) {
        content(buffered, !strcmp(argv[1], "checkzero") ?
            "ordinary other filesystem\n" : "ordinary frUVh filesystem\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "resumezero") || !strcmp(argv[1], "resumeone")) {
        int zero = !strcmp(argv[1], "resumezero");
        fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        if (zero) {
            content(buffered, old);
            REQUIRE(pwrite(fd, "other", 5, 9) == 5);
            content(buffered, "ordinary other filesystem\n");
        } else {
            content(buffered, first);
            REQUIRE(pwrite(fd, "UV", 2, 11) == 2);
            content(buffered, "ordinary frUVh filesystem\n");
        }
        REQUIRE(fdatasync(fd) == 0);
        REQUIRE(fsync(fd) == -1 && errno == EOPNOTSUPP);
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "foldretirenew")) {
        content(buffered, "Ordinary frZYh FSl!system\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "foldretire") || !strcmp(argv[1], "foldretirefault")) {
        const int failing = !strcmp(argv[1], "foldretirefault");
        content(buffered, new);
        fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        if (failing) {
            char byte;
            REQUIRE(pwrite(fd, "!", 1, 18) == -1 && errno == EIO);
            REQUIRE(pread(buffered, &byte, 1, 0) == -1 && errno == EIO);
            REQUIRE(fdatasync(fd) == -1 && errno == EIO);
        } else {
            REQUIRE(pwrite(fd, "!", 1, 18) == 1);
            REQUIRE(fdatasync(fd) == 0);
            content(buffered, "Ordinary frZYh FSl!system\n");
        }
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "fault") || !strcmp(argv[1], "partial")) {
        char byte;
        content(buffered, old);
        fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        if (!strcmp(argv[1], "partial")) {
            REQUIRE(pwrite(fd, "fresh", 5, 9) == 5);
            REQUIRE(fdatasync(fd) == 0);
            content(buffered, first);
            REQUIRE(pwrite(fd, "ZY", 2, 11) == -1 && errno == EIO);
        } else {
            REQUIRE(pwrite(fd, "fresh", 5, 9) == -1 && errno == EIO);
        }
        REQUIRE(pread(buffered, &byte, 1, 0) == -1 && errno == EIO);
        REQUIRE(pwrite(fd, "bad", 3, 0) == -1 && errno == EIO);
        REQUIRE(fdatasync(fd) == -1 && errno == EIO);
        REQUIRE(fsync(fd) == -1 && errno == EIO);
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    const int live = !strcmp(argv[1], "live");
    const int livefault = !strcmp(argv[1], "livefault");
    REQUIRE(!strcmp(argv[1], "write") || live || livefault);
    content(buffered, old);
    fd = open(argv[2], O_RDWR | O_CLOEXEC);
    REQUIRE(fd >= 0);
    REQUIRE(pwrite(fd, "bad", 3, 0) == -1 && errno == EOPNOTSUPP);
    REQUIRE(ftruncate(fd, 0) == -1 && errno == EOPNOTSUPP);
    REQUIRE(close(fd) == 0);
    fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
    REQUIRE(fd >= 0);
    REQUIRE(pwrite(fd, "bad", 3, sizeof(old) - 2) == -1 && errno == EOPNOTSUPP);
    content(buffered, old);
    REQUIRE(pwrite(fd, "fresh", 5, 9) == 5);
    REQUIRE(fdatasync(fd) == 0);
    content(buffered, first);
    REQUIRE(pwrite(fd, "ZY", 2, 11) == 2);
    content(buffered, "ordinary frZYh filesystem\n");
    REQUIRE(pwrite(fd, "FS", 2, 15) == 2);
    content(buffered, "ordinary frZYh FSlesystem\n");
    for (unsigned i = 3; i < 32; ++i)
        REQUIRE(pwrite(fd, i & 1 ? "O" : "o", 1, 0) == 1);
    REQUIRE(fdatasync(fd) == 0);
    content(buffered, new);
    REQUIRE(fsync(fd) == -1 && errno == EOPNOTSUPP);
    if (live) {
        struct stat before, after, observer;
        REQUIRE(fstat(fd, &before) == 0);
        REQUIRE(pwrite(fd, "!", 1, 24) == 1);
        REQUIRE(fdatasync(fd) == 0);
        content(buffered, "Ordinary frZYh FSlesyste!\n");
        REQUIRE(fstat(fd, &after) == 0 && fstat(buffered, &observer) == 0);
        REQUIRE(before.st_dev == after.st_dev && before.st_ino == after.st_ino);
        REQUIRE(after.st_dev == observer.st_dev && after.st_ino == observer.st_ino);
        REQUIRE(after.st_nlink == before.st_nlink && after.st_size == before.st_size);
    } else if (livefault) {
        char byte;
        REQUIRE(pwrite(fd, "!", 1, 24) == -1 && errno == EIO);
        REQUIRE(pread(buffered, &byte, 1, 0) == -1 && errno == EIO);
        REQUIRE(pwrite(fd, "!", 1, 24) == -1 && errno == EIO);
        REQUIRE(fdatasync(fd) == -1 && errno == EIO);
    } else {
        content(buffered, new);
    }
    REQUIRE(close(fd) == 0 && close(buffered) == 0);
    return 0;
}
