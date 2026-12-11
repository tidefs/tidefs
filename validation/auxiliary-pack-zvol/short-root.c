// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Inject faults only in the selected reads of disposable fixture files.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>

ssize_t pread64(int fd, void *buf, size_t count, off64_t at)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *member = getenv("TIDEFS_SHORT_ROOT");
    const char *binding_at = getenv("TIDEFS_SHORT_BINDING_AT");
    const char *packs = getenv("TIDEFS_FAIL_PACK_SPAN");
    const char *first_packs = getenv("TIDEFS_FAIL_PACK_FIRST");
    const char *opening_packs = getenv("TIDEFS_SHORT_PACK_OPEN");
    struct stat st;
    int short_root = member && !binding_at && count == 8192 && fstat(fd, &st) == 0 &&
        at == st.st_size - (1 << 20) + 4096;
    int short_binding = member && binding_at && count == 8192 && at == strtoll(binding_at, NULL, 10);
    int fail_first = first_packs && count == 8192 && at == 0;
    int short_opening = opening_packs && count > 8192 && at == 0;
    if (short_root || short_binding || fail_first || short_opening || (packs && count > 4096 && at > 0)) {
        char link[64], path[PATH_MAX];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t len = readlink(link, path, sizeof path - 1);
        if (len >= 0) {
            path[len] = '\0';
            if (short_root && strcmp(path, member) == 0)
                count = 4096;
            if (short_binding && strcmp(path, member) == 0) {
                static const char message[] = "injected short binding read\n";
                (void)write(STDERR_FILENO, message, sizeof message - 1);
                count = 4096;
            }
            if (fail_first) {
                size_t prefix = strlen(first_packs);
                if (strncmp(path, first_packs, prefix) == 0 && path[prefix] == '/' &&
                    len >= 6 && strcmp(path + len - 6, ".tpack") == 0) {
                    static const char message[] = "injected first pack pair EIO\n";
                    (void)write(STDERR_FILENO, message, sizeof message - 1);
                    errno = EIO;
                    return -1;
                }
            }
            if (short_opening) {
                size_t prefix = strlen(opening_packs);
                if (strncmp(path, opening_packs, prefix) == 0 && path[prefix] == '/' &&
                    len >= 6 && strcmp(path + len - 6, ".tpack") == 0) {
                    static const char message[] = "shortened pack opening\n";
                    (void)write(STDERR_FILENO, message, sizeof message - 1);
                    count = 4096;
                }
            }
            if (packs) {
                size_t prefix = strlen(packs);
                if (strncmp(path, packs, prefix) == 0 && path[prefix] == '/') {
                    static const char message[] = "injected pack span EIO\n";
                    (void)write(STDERR_FILENO, message, sizeof message - 1);
                    errno = EIO;
                    return -1;
                }
            }
        }
    }
    return real(fd, buf, count, at);
}
