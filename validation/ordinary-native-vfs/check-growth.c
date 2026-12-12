/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "growth:%d: %s: %s\n", \
        __LINE__, #x, strerror(errno)); exit(1); } } while (0)

static const char prefix[] = "tidefs-growth-base\n";
static const char suffix[] = "tidefs-growth-second\n";

static void check_file(int fd, int state)
{
    const size_t a = sizeof(prefix) - 1, b = sizeof(suffix) - 1;
    struct stat attr;
    char actual[sizeof(prefix) + sizeof(suffix)];
    const size_t length = state == 0 ? 0 : a + (state == 2 ? b : 0);

    CHECK(fstat(fd, &attr) == 0);
    CHECK(S_ISREG(attr.st_mode) && attr.st_nlink == 1 && (attr.st_mode & 0777) == 0644);
    CHECK(attr.st_size == (off_t)length);
    CHECK(pread(fd, actual, sizeof(actual), 0) == (ssize_t)length);
    if (state > 0)
        CHECK(memcmp(actual, prefix, a) == 0);
    if (state == 2)
        CHECK(memcmp(actual + a, suffix, b) == 0);
    CHECK(pread(fd, actual, sizeof(actual), (off_t)length) == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc == 4);
    const char *phase = argv[1];
    const int old = atoi(argv[3]);
    CHECK(old == 0 || old == 1);
    int dir = open(argv[2], O_RDONLY | O_DIRECTORY);
    CHECK(dir >= 0);
    if (!strcmp(phase, "growseed")) {
        CHECK(close(openat(dir, "subdir/grow", O_WRONLY | O_CREAT | O_EXCL, 0644)) == 0);
    } else if (!strcmp(phase, "growlive") || !strcmp(phase, "growfault")) {
        struct stat st;
        char byte;
        int fd = openat(dir, "subdir/grow", O_RDWR);
        int keep = openat(dir, "subdir/ordinary", O_RDONLY);
        CHECK(fd >= 0 && keep >= 0);
        check_file(fd, old);
        off_t pos = lseek(fd, 0, SEEK_END);
        CHECK(pos == (old ? (off_t)sizeof(prefix) - 1 : 0));
        CHECK(pwrite(fd, "x", 1, pos + 1) == -1 && errno == EOPNOTSUPP);
        CHECK(lseek(fd, 0, SEEK_CUR) == pos);
        check_file(fd, old);
        const char *data = old ? suffix : prefix;
        size_t len = strlen(data);
        if (!strcmp(phase, "growfault")) {
            CHECK(write(fd, data, len) == -1 && errno == EIO);
            CHECK(lseek(fd, 0, SEEK_CUR) == pos);
            CHECK(fstat(fd, &st) == -1 && errno == EIO);
            CHECK(pread(keep, &byte, 1, 0) == -1 && errno == EIO);
            CHECK(fsync(fd) == -1 && errno == EIO);
        } else {
            CHECK(write(fd, data, len) == (ssize_t)len);
            CHECK(lseek(fd, 0, SEEK_CUR) == pos + (off_t)len);
            check_file(fd, old + 1);
            CHECK(fsync(fd) == 0);
            CHECK(pread(keep, &byte, 1, 0) == 1 && byte == 'o');
        }
        CHECK(close(fd) == 0 && close(keep) == 0);
    } else {
        int fd = openat(dir, "subdir/grow", O_RDONLY);
        CHECK(fd >= 0);
        check_file(fd, !strcmp(phase, "growold") ? old : old + 1);
        CHECK(close(fd) == 0);
    }
    CHECK(close(dir) == 0);
    printf("M3:checked-%s-%d\n", phase, old);
    return 0;
}
