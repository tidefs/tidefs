/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    int rc = real(fd);
    const char *target = getenv("TIDEFS_TEST_CUT_MEMBER");
    char link[64], path[4096];
    unsigned char label[298];
    if (rc != 0 || !target)
        return rc;
    snprintf(link, sizeof(link), "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, path, sizeof(path) - 1);
    if (n < 0)
        return rc;
    path[n] = 0;
    if (strcmp(path, target) != 0)
        return rc;
    if (pread(fd, label, sizeof(label), (64 << 20) - (256 << 10)) == sizeof(label)
        && label[297] == 2) {
        static const char witness[] = "CUT-AFTER-BACKUP-SYNC\n";
        if (write(STDERR_FILENO, witness, sizeof(witness) - 1) != sizeof(witness) - 1)
            _exit(80);
        raise(SIGKILL);
        _exit(81);
    }
    return rc;
}
