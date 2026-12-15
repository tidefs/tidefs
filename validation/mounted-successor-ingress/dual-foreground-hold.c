// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

static void before_io(int fd) {
    struct stat expected, now;
    if (stat(getenv("QA_MEMBER"), &expected) || fstat(fd, &now)) _exit(80);
    if (expected.st_dev != now.st_dev || expected.st_ino != now.st_ino) return;
    static atomic_flag held = ATOMIC_FLAG_INIT;
    if (atomic_flag_test_and_set(&held)) return;
    int marker = open(getenv("QA_HELD"), O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (marker < 0 || close(marker)) _exit(81);
    int gate = open(getenv("QA_GATE"), O_RDONLY | O_CLOEXEC);
    char action;
    if (gate < 0 || read(gate, &action, 1) != 1 || close(gate) || action != '+') _exit(82);
}


int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(84);
    before_io(fd);
    return real(fd);
}
