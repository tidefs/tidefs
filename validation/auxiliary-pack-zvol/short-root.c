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

/* A fixture arms each fault by making its private marker point to the
 * exact pack. Removing the marker restores the same live pack inode. */
static int points_to(const char *variable, const char *path)
{
    const char *marker = getenv(variable);
    if (!marker) return 0;
    char target[PATH_MAX];
    ssize_t n = readlink(marker, target, sizeof target - 1);
    if (n < 0) return 0;
    target[n] = '\0';
    return strcmp(target, path) == 0;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t at)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *member = getenv("TIDEFS_SHORT_ROOT");
    const char *binding_at = getenv("TIDEFS_SHORT_BINDING_AT");
    const char *packs = getenv("TIDEFS_FAIL_PACK_SPAN");
    const char *first_packs = getenv("TIDEFS_FAIL_PACK_FIRST");
    struct stat st;
    int short_root = member && !binding_at && count == 8192 && fstat(fd, &st) == 0 &&
        at == st.st_size - (1 << 20) + 4096;
    int short_binding = member && binding_at && count == 8192 && at == strtoll(binding_at, NULL, 10);
    int fail_first = first_packs && count == 8192 && at == 0;
    int fault_pack = (at == 0 && (count == 4096 || count == 8192)) ||
                     (at == 4096 && count == 4096);
    fault_pack = fault_pack && (getenv("TIDEFS_FAIL_EXACT_HEADER") || getenv("TIDEFS_FAIL_EXACT_BODY"));
    if (short_root || short_binding || fail_first || fault_pack || (packs && count > 4096 && at > 0)) {
        char link[64], path[PATH_MAX];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t len = readlink(link, path, sizeof path - 1);
        if (len >= 0) {
            path[len] = '\0';
            if (fault_pack) {
                int header = at == 0 && points_to("TIDEFS_FAIL_EXACT_HEADER", path);
                int body = (at == 0 ? count == 8192 : 1) &&
                           points_to("TIDEFS_FAIL_EXACT_BODY", path);
                if (header || body) {
                    const char *message = count == 8192 ? "injected pack pair EIO\n" :
                        header ? "injected exact pack header EIO\n" : "injected exact pack body EIO\n";
                    (void)write(STDERR_FILENO, message, strlen(message));
                    errno = EIO;
                    return -1;
                }
            }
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
