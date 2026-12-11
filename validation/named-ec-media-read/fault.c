/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Fail only a read that physically covers the chosen shard witness. The
 * configuration is changed atomically by the driver between requests. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(191);
    const char *config = getenv("TIDEFS_TEST_FAULT_RANGES");
    if (config && count >= 4096 && offset >= 0) {
        char link[64], actual[4096], member[4096];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t n = readlink(link, actual, sizeof actual - 1);
        FILE *ranges = fopen(config, "r");
        if (n >= 0 && ranges) {
            actual[n] = '\0';
            unsigned long long at;
            while (fscanf(ranges, "%4095s %llu", member, &at) == 2) {
                if (strcmp(member, actual) || at < (unsigned long long)offset ||
                    at - (unsigned long long)offset >= count) continue;
                if (fclose(ranges)) _exit(192);
                const char *hits = getenv("TIDEFS_TEST_FAULT_HITS");
                int log = open(hits, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
                if (log < 0 || dprintf(log, "%s %llu\n", member, at) < 0 || close(log)) _exit(193);
                errno = EIO;
                return -1;
            }
        }
        if (ranges && fclose(ranges)) _exit(194);
    }
    return real(fd, buf, count, offset);
}
