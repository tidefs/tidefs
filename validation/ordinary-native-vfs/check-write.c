/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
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

static int same_time(struct timespec a, struct timespec b)
{
    return a.tv_sec == b.tv_sec && a.tv_nsec == b.tv_nsec;
}

static void stamp(const char *label, const struct stat *st)
{
    printf("M3:mtime-ctime-%s=%lld.%09ld:%lld.%09ld\n", label,
           (long long)st->st_mtim.tv_sec, st->st_mtim.tv_nsec,
           (long long)st->st_ctim.tv_sec, st->st_ctim.tv_nsec);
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
    if (!strcmp(argv[1], "viewdirect")) {
        unsigned char aligned[4096] __attribute__((aligned(4096)));
        char expected[sizeof(old)];
        ssize_t size = pread(buffered, expected, sizeof(expected), 0);
        REQUIRE(size == sizeof(old) - 1);
        fd = open(argv[2], O_DIRECT | O_RDONLY | O_CLOEXEC);
        REQUIRE(fd >= 0);
        REQUIRE(pread(fd, aligned, sizeof(aligned), 0) == size);
        REQUIRE(!memcmp(aligned, expected, size));
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "metasync") || !strcmp(argv[1], "metasyncfault")) {
        const int failing = !strcmp(argv[1], "metasyncfault");
        struct stat before, first_write, latest, observer;
        struct timespec delay = { .tv_nsec = 10000000 };
        char byte;

        content(buffered, old);
        fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        REQUIRE(fstat(fd, &before) == 0);
        stamp("before", &before);
        REQUIRE(pwrite(fd, "fresh", 5, 9) == 5);
        REQUIRE(fstat(fd, &first_write) == 0);
        REQUIRE(nanosleep(&delay, NULL) == 0);
        REQUIRE(pwrite(fd, "ZY", 2, 11) == 2 && fdatasync(fd) == 0);
        REQUIRE(fstat(fd, &latest) == 0);
        REQUIRE(!same_time(before.st_mtim, latest.st_mtim));
        REQUIRE(!same_time(first_write.st_mtim, latest.st_mtim));
        REQUIRE(same_time(latest.st_mtim, latest.st_ctim));
        stamp("expected", &latest);
        if (failing) {
            REQUIRE(fsync(fd) == -1 && errno == EIO);
            REQUIRE(fsync(buffered) == -1 && errno == EIO);
            REQUIRE(fdatasync(fd) == -1 && errno == EIO);
            REQUIRE(pread(buffered, &byte, 1, 0) == -1 && errno == EIO);
            REQUIRE(pwrite(fd, "!", 1, 24) == -1 && errno == EIO);
        } else {
            REQUIRE(fsync(buffered) == 0 && fsync(fd) == 0);
            REQUIRE(fstat(buffered, &observer) == 0);
            REQUIRE(same_time(latest.st_mtim, observer.st_mtim));
            REQUIRE(same_time(latest.st_ctim, observer.st_ctim));
            REQUIRE(same_time(before.st_atim, observer.st_atim));
            REQUIRE(before.st_ino == observer.st_ino && before.st_size == observer.st_size);
            content(buffered, "ordinary frZYh filesystem\n");
        }
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "fullsyncforeign") || !strcmp(argv[1], "fullsynccold")) {
        char peer[256];
        int n = snprintf(peer, sizeof(peer), "%s.peer", argv[2]);
        const int cold = !strcmp(argv[1], "fullsynccold");
        struct stat before, after;
        REQUIRE(n > 0 && (size_t)n < sizeof(peer));
        int dsync = open(peer, cold ? O_RDONLY | O_CLOEXEC : O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(dsync >= 0);
        if (cold) {
            content(buffered, "Xrdinary named filesystem\n");
            content(dsync, "ordinary frZYh filesystem\n");
            REQUIRE(fstat(buffered, &after) == 0);
            stamp("observed", &after);
        } else {
            content(dsync, old);
            content(buffered, old);
            REQUIRE(fstat(buffered, &before) == 0);
            REQUIRE(pwrite(dsync, "fresh", 5, 9) == 5);
            fd = open(argv[2], O_RDWR | O_SYNC | O_CLOEXEC);
            REQUIRE(fd >= 0);
            REQUIRE(lseek(fd, 0, SEEK_CUR) == 0);
            REQUIRE(write(fd, "X", 1) == 1);
            REQUIRE(lseek(fd, 0, SEEK_CUR) == 1);
            content(buffered, "Xrdinary named filesystem\n");
            content(dsync, first);
            REQUIRE(fstat(buffered, &after) == 0);
            REQUIRE(before.st_ino == after.st_ino && before.st_size == after.st_size);
            REQUIRE(same_time(before.st_atim, after.st_atim));
            REQUIRE(!same_time(before.st_mtim, after.st_mtim));
            REQUIRE(same_time(after.st_mtim, after.st_ctim));
            stamp("expected", &after);
            REQUIRE(pwrite(dsync, "ZY", 2, 11) == 2 && fdatasync(dsync) == 0);
            content(dsync, "ordinary frZYh filesystem\n");
            REQUIRE(close(fd) == 0);
        }
        REQUIRE(close(dsync) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "fullsync") || !strcmp(argv[1], "fullsyncfault")) {
        const int failing = !strcmp(argv[1], "fullsyncfault");
        struct stat before, data_only, after;
        struct timespec delay = { .tv_nsec = 10000000 };
        int dsync;
        char byte;

        content(buffered, old);
        dsync = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(dsync >= 0);
        REQUIRE(fstat(buffered, &before) == 0);
        stamp("before", &before);
        REQUIRE(pwrite(dsync, "fresh", 5, 9) == 5 && fdatasync(dsync) == 0);
        REQUIRE(close(dsync) == 0);
        REQUIRE(fstat(buffered, &data_only) == 0);
        REQUIRE(nanosleep(&delay, NULL) == 0);
        fd = open(argv[2], O_RDWR | O_SYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        REQUIRE(lseek(fd, 11, SEEK_SET) == 11);
        if (failing) {
            REQUIRE(write(fd, "ZY", 2) == -1 && errno == EIO);
            REQUIRE(lseek(fd, 0, SEEK_CUR) == 11);
            REQUIRE(fsync(buffered) == -1 && errno == EIO);
            REQUIRE(pread(buffered, &byte, 1, 0) == -1 && errno == EIO);
        } else {
            REQUIRE(write(fd, "ZY", 2) == 2);
            REQUIRE(lseek(fd, 0, SEEK_CUR) == 13);
            REQUIRE(fstat(buffered, &after) == 0);
            REQUIRE(!same_time(before.st_mtim, after.st_mtim));
            REQUIRE(!same_time(data_only.st_mtim, after.st_mtim));
            REQUIRE(same_time(after.st_mtim, after.st_ctim));
            REQUIRE(same_time(before.st_atim, after.st_atim));
            REQUIRE(before.st_ino == after.st_ino && before.st_size == after.st_size);
            stamp("expected", &after);
            content(buffered, "ordinary frZYh filesystem\n");
        }
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "metaverify")) {
        struct stat st;
        REQUIRE(fstat(buffered, &st) == 0);
        stamp("observed", &st);
        content(buffered, "ordinary frZYh filesystem\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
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
    if (!strcmp(argv[1], "first") || !strcmp(argv[1], "old")) {
        content(buffered, !strcmp(argv[1], "first") ? first : old);
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "checkzero") || !strcmp(argv[1], "checkone")) {
        content(buffered, !strcmp(argv[1], "checkzero") ?
            "ordinary other filesystem\n" : "ordinary frUVh filesystem\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "foldzero")) {
        fd = open(argv[2], O_RDWR | O_DSYNC | O_CLOEXEC);
        REQUIRE(fd >= 0);
        content(buffered, "ordinary other filesystem\n");
        REQUIRE(fsync(fd) == 0);
        content(buffered, "ordinary other filesystem\n");
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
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
        REQUIRE(close(fd) == 0 && close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "foldretirenew")) {
        content(buffered, "Ordinary frZYh FSl!system\n");
        REQUIRE(close(buffered) == 0);
        return 0;
    }
    if (!strcmp(argv[1], "foldretire") || !strcmp(argv[1], "foldretirefault") ||
        !strcmp(argv[1], "foldretirefull")) {
        const int failing = !strcmp(argv[1], "foldretirefault");
        const int sync_mode = !strcmp(argv[1], "foldretirefull") ? O_SYNC : O_DSYNC;
        content(buffered, new);
        fd = open(argv[2], O_RDWR | sync_mode | O_CLOEXEC);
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
    const int alternate = !strcmp(argv[1], "writealternate");
    const int overwritten = !strcmp(argv[1], "writeoverwritten");
    const char *final = alternate ? "Xrdinary frZYh FSlesystem\n" : new;
    REQUIRE(!strcmp(argv[1], "write") || alternate || overwritten || live || livefault);
    content(buffered, old);
    fd = open(argv[2], O_RDWR | O_CLOEXEC);
    REQUIRE(fd >= 0);
    REQUIRE(pwrite(fd, "bad", 3, 0) == -1 && errno == EOPNOTSUPP);
    REQUIRE(ftruncate(buffered, sizeof(old) + 1) == -1 && errno == EINVAL);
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
        REQUIRE(pwrite(fd, (i == 31 && alternate) || (i == 3 && overwritten) ? "X" :
                       (i & 1 ? "O" : "o"), 1, 0) == 1);
    REQUIRE(fdatasync(fd) == 0);
    content(buffered, final);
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
        content(buffered, final);
    }
    REQUIRE(close(fd) == 0 && close(buffered) == 0);
    return 0;
}
