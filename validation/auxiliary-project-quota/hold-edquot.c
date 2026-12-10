// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Delay the first real project allocation refusal, not the allocation itself.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t at)
{
    ssize_t result = syscall(SYS_pwrite64, fd, buf, count, at);
    if (result != -1 || errno != EDQUOT)
        return result;

    const char *tier = getenv("TIDEFS_TEST_EDQUOT_DIRECTORY");
    const char *gate = getenv("TIDEFS_TEST_EDQUOT_GATE");
    struct stat st;
    if (tier && gate && fstat(fd, &st) == 0 && st.st_nlink == 0) {
        char path[PATH_MAX], link[64];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t len = readlink(link, path, sizeof path - 1);
        size_t prefix = strlen(tier);
        if (len > 0 && (size_t)len > prefix &&
            strncmp(path, tier, prefix) == 0 && path[prefix] == '/') {
            char seen[PATH_MAX], release[PATH_MAX];
            if (snprintf(seen, sizeof seen, "%s/refused", gate) >= (int)sizeof seen ||
                snprintf(release, sizeof release, "%s/release", gate) >= (int)sizeof release)
                _exit(80);
            int marker = open(seen, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
            if (marker >= 0) {
                close(marker);
                for (int i = 0; access(release, F_OK) != 0; ++i) {
                    if (i == 3000)
                        _exit(81);
                    nanosleep(&(const struct timespec){.tv_nsec = 10000000}, NULL);
                }
            } else {
                if (errno != EEXIST)
                    _exit(82);
                if (snprintf(seen, sizeof seen, "%s/retry-refused", gate) >= (int)sizeof seen)
                    _exit(80);
                marker = open(seen, O_WRONLY | O_CLOEXEC | O_CREAT, 0600);
                if (marker < 0)
                    _exit(82);
                close(marker);
            }
        }
    }
    errno = EDQUOT;
    return -1;
}
