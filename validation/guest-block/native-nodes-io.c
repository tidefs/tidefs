/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#define SIZE 4096
#define DEVICE "/dev/tidefs-cluster"
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "line %d: %s errno=%d\n", __LINE__, #x, errno); exit(1); } } while (0)
static unsigned char data[SIZE] __attribute__((aligned(SIZE)));
static void block(int fd, int n, int byte, int write)
{
    off_t at = (off_t)n * SIZE;
    if (write) {
        memset(data, byte, SIZE);
        CHECK(pwrite(fd, data, SIZE, at) == SIZE);
        CHECK(fdatasync(fd) == 0);
    }
    memset(data, 0x7f, SIZE);
    CHECK(pread(fd, data, SIZE, at) == SIZE);
    for (int i = 0; i != SIZE; ++i) CHECK(data[i] == byte);
}
static void minority(int fd, const char *mode)
{
    const int write = !strcmp(mode, "minority-write");
    char line[64];
    puts("NATIVE-WARM exact");
    CHECK(fflush(stdout) == 0);
    CHECK(fgets(line, sizeof(line), stdin) && !strcmp(line, "MINORITY\n"));
    memset(data, 0x7f, SIZE);
    errno = 0;
    if (write) {
        CHECK(pwrite(fd, data, SIZE, 0) == -1 && errno == EIO);
    } else {
        CHECK(pread(fd, data, SIZE, 0) == -1 && errno == EIO);
        for (int i = 0; i != SIZE; ++i) CHECK(data[i] == 0x7f);
    }
    CHECK(close(fd) == 0);
    printf("NATIVE-MINORITY %s EIO\n", write ? "write" : "read");
}
int main(int argc, char **argv)
{
    CHECK(argc == 2);
    CHECK(open(DEVICE, O_RDONLY) == -1 && errno == EOPNOTSUPP);
    int fd = open(DEVICE, O_RDWR | O_DIRECT | O_CLOEXEC);
    CHECK(fd >= 0);
    if (!strcmp(argv[1], "recall")) {
        memset(data, 0x7f, SIZE);
        CHECK(pread(fd, data, SIZE, 0) == -1 && errno == EIO);
        for (int i = 0; i != SIZE; ++i) CHECK(data[i] == 0x7f);
        CHECK(close(fd) == 0);
        puts("NATIVE-RECALLED EIO buffer unchanged");
        return 0;
    }
    block(fd, 0, 0, 0);
    if (!strcmp(argv[1], "owner-death")) {
        char line[64];
        puts("NATIVE-DEATH-WARM exact");
        CHECK(fflush(stdout) == 0);
        CHECK(fgets(line, sizeof(line), stdin) && !strcmp(line, "OWNER DIED\n"));
        memset(data, 0x7f, SIZE);
        CHECK(pread(fd, data, SIZE, 0) == -1 && errno == EIO);
        for (int i = 0; i != SIZE; ++i) CHECK(data[i] == 0x7f);
        CHECK(open(DEVICE, O_RDONLY | O_DIRECT | O_CLOEXEC) == -1 && errno == ENODEV);
        CHECK(close(fd) == 0);
        puts("NATIVE-OWNER-DIED EIO buffer unchanged");
    } else if (!strcmp(argv[1], "minority-read") || !strcmp(argv[1], "minority-write")) {
        minority(fd, argv[1]);
    } else if (!strcmp(argv[1], "lose-reply")) {
        char line[64];
        block(fd, 1, 'A', 1);
        puts("NATIVE-FIRST-WRITE settled");
        CHECK(fflush(stdout) == 0);
        CHECK(fgets(line, sizeof(line), stdin) && !strcmp(line, "LOSE REPLY\n"));
        block(fd, 2, 'B', 1);
        block(fd, 3, 0, 0);
        CHECK(close(fd) == 0);
        puts("NATIVE-WRITES exact");
    } else if (!strcmp(argv[1], "after-origin")) {
        block(fd, 1, 0, 0);
        block(fd, 770, 0xd4, 0);
        block(fd, 771, 0, 0);
        CHECK(close(fd) == 0);
        puts("NATIVE-ORIGIN-COLD exact");
    } else if (!strcmp(argv[1], "after-loss")) {
        block(fd, 1, 'A', 0);
        block(fd, 2, 'B', 0);
        block(fd, 3, 0, 0);
        CHECK(close(fd) == 0);
        puts("NATIVE-LOST-REPLY exact");
    } else if (!strcmp(argv[1], "write")) {
        block(fd, 1, 'A', 1);
        block(fd, 2, 'B', 1);
        block(fd, 3, 0, 0);
        CHECK(close(fd) == 0);
        puts("NATIVE-WRITES exact");
    } else {
        CHECK(!strcmp(argv[1], "read"));
        block(fd, 1, 'A', 0);
        block(fd, 2, 'B', 0);
        block(fd, 3, 'C', 0);
        CHECK(close(fd) == 0);
        puts("NATIVE-HANDBACK exact");
    }
}
