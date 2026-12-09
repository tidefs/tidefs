// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static int successor(int committed)
{
    unsigned char first[812], second[733];
    int fd = open("/mnt/fresh", O_RDONLY);
    if (fd < 0 || read(fd, first, sizeof(first)) != 811 || close(fd)) {
        fputs("successor: wrong predecessor length or read failure\n", stderr);
        return 1;
    }
    for (unsigned int i = 0; i < 811; ++i) {
        if (first[i] != (committed && i < 64 ? 0xcb : (unsigned char)(i * 29 + 17))) {
            fputs("successor: wrong predecessor bytes\n", stderr);
            return 1;
        }
    }
    for (unsigned int i = 0; i < sizeof(second); ++i)
        second[i] = (unsigned char)(i * 41 + 103);
    if (open("/mnt/successor", O_RDONLY) != -1 || errno != ENOENT) {
        fputs("successor: destination was not absent before create\n", stderr);
        return 1;
    }
    fd = open("/mnt/successor", O_CREAT | O_EXCL | O_RDWR, 0600);
    int dir = open("/mnt", O_DIRECTORY | O_RDONLY);
    if (fd < 0 || dir < 0 || write(fd, second, sizeof(second)) != sizeof(second) ||
        fsync(fd) || fsync(dir) || close(fd) || close(dir)) {
        perror("successor file and directory sync");
        return 1;
    }
    return 0;
}

static int sync_write(int flag)
{
    const char *path = "/mnt/fresh";
    int fd = open(path, O_RDWR | flag | O_APPEND);
    if (fd >= 0 || errno != EOPNOTSUPP) {
        fputs("synchronous append was not refused\n", stderr);
        return 1;
    }
    fd = open(path, O_RDWR | flag);
    if (fd < 0) {
        perror("synchronous open");
        return 1;
    }
    unsigned char pending[64], exact[64];
    memset(pending, 0xcb, sizeof(pending));
    if (pwrite(fd, pending, sizeof(pending), 0) != sizeof(pending)) {
        perror("synchronous write");
        return 1;
    }
    if (pread(fd, exact, sizeof(exact), 0) != sizeof(exact) || memcmp(exact, pending, sizeof(exact))) {
        fputs("synchronous descriptor readback failed\n", stderr);
        return 1;
    }
    puts("m4:synchronous-write-returned");
    if (fflush(stdout))
        return 1;
    // Do not sync or close. The supervisor kills the process that owns the member.
    for (;;)
        pause();
}

int main(int argc, char **argv)
{
    if (argc == 2 && !strcmp(argv[1], "sync"))
        return sync_write(O_SYNC);
    if (argc == 2 && !strcmp(argv[1], "dsync"))
        return sync_write(O_DSYNC);
    if (argc == 2 && strcmp(argv[1], "successor") == 0)
        return successor(1);
    if (argc == 2 && strcmp(argv[1], "successor-original") == 0)
        return successor(0);
    if (argc == 2 && strcmp(argv[1], "inflight") == 0) {
        unsigned char pending[64];
        memset(pending, 0xcb, sizeof(pending));
        int fd = open("/mnt/fresh", O_WRONLY);
        if (fd < 0 || pwrite(fd, pending, sizeof(pending), 0) != sizeof(pending)) {
            perror("second write");
            return 1;
        }
        return close(fd);
    }
    unsigned char data[811];
    for (unsigned int i = 0; i < sizeof(data); ++i)
        data[i] = (unsigned char)(i * 29 + 17);
    int fd = open("/mnt/fresh", O_CREAT | O_EXCL | O_RDWR, 0600);
    int dir = open("/mnt", O_DIRECTORY | O_RDONLY);
    if (fd < 0 || dir < 0 || write(fd, data, sizeof(data)) != sizeof(data) ||
        fsync(fd) || fsync(dir) || close(fd) || close(dir)) {
        perror("guest file and directory sync");
        return 1;
    }
    return 0;
}
