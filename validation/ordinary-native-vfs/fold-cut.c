/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    const unsigned char *p = buf;
    const char *key = getenv("TIDEFS_TEST_CUT_HEAD");
    static const char hex[] = "0123456789abcdef";
    if (!real) _exit(80);
    if (key && strlen(key) == 64 && offset >= 294912 && count >= 224 &&
        !memcmp(p, "VLOSREC1\3\0\2\0", 12)) {
        char observed[64];
        for (size_t i = 0; i < 32; ++i) {
            observed[2*i] = hex[p[56+i] >> 4];
            observed[2*i+1] = hex[p[56+i] & 15];
        }
        if (!memcmp(key, observed, sizeof observed)) {
            struct stat d, f;
            if (stat("/dev/vda", &d) || fstat(fd, &f) || !S_ISBLK(f.st_mode) ||
                d.st_rdev != f.st_rdev) _exit(81);
            static const char marker[] = "M3:ordinary-fold-before-head-retire\n";
            int console = open("/dev/console", O_WRONLY | O_CLOEXEC);
            if (console < 0 || write(console, marker, sizeof marker - 1) != sizeof marker - 1)
                _exit(82);
            close(console);
            for (;;) pause();
        }
    }
    return real(fd, buf, count, offset);
}
