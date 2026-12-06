/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY);
    if (fd < 0) { perror("open directory"); return 1; }
    if (fsync(fd) || fdatasync(fd)) { perror("sync directory"); return 1; }
    /* Open the stream after syncing: libc has not buffered any names. */
    DIR *dir = fdopendir(fd);
    if (!dir) { perror("fdopendir"); return 1; }
    const char *names[] = {".", "..", "other", "records"};
    unsigned seen = 0;
    for (;;) {
        errno = 0;
        struct dirent *entry = readdir(dir);
        if (!entry) {
            if (errno) { perror("readdir after sync"); return 1; }
            break;
        }
        unsigned i = 0;
        while (i < 4 && strcmp(entry->d_name, names[i])) ++i;
        if (i == 4 || (seen & (1U << i))) return 1;
        seen |= 1U << i;
    }
    return closedir(dir) != 0 || seen != 15;
}
