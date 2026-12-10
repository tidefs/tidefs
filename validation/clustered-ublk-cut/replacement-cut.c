// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* The canonical log appends term:u64, index:u64, kind:u8, then the payload.
 * Park before writing the uniform successor entry (kind 5). A joint entry
 * (kind 4) and all preceding syncs run unmodified. The host cuts live kernels;
 * this hook never returns success or advances the journal past the cut. */
ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real_write)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real_write) _exit(191);
    const unsigned char *b = buf;
    if (count < 21 || count > 361 || b[16] != 5 || b[17] < 1 || b[17] > 3)
        return real_write(fd, buf, count);

    char fd_name[64], path[128];
    const char entries[] = "/state/private/voter/entries";
    snprintf(fd_name, sizeof fd_name, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(fd_name, path, sizeof path);
    if (n != (ssize_t)(sizeof entries - 1) || memcmp(path, entries, sizeof entries - 1))
        return real_write(fd, buf, count);
    if ((size_t)(b[18] | (b[19] << 8)) != count - 20)
        return real_write(fd, buf, count);
    const char marker[] = "CUT-PARK-BEFORE-FINAL\n";
    if (real_write(STDERR_FILENO, marker, sizeof marker - 1) != sizeof marker - 1)
        _exit(192);
    sleep(120);
    _exit(193);
}
