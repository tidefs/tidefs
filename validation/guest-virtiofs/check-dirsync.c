/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _XOPEN_SOURCE 700
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* Keep both descriptors open across the last unlink. */
static int unlink_and_sync(void)
{
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open root"); return 1; }
    int fd = openat(dir, "other", O_RDONLY);
    if (fd < 0) { perror("open other"); return 1; }
    if (unlinkat(dir, "other", 0)) { perror("unlink other"); return 1; }
    errno = 0;
    if (openat(dir, "other", O_RDONLY) != -1 || errno != ENOENT) {
        fputs("unlinked name still present or wrong errno\n", stderr); return 1;
    }
    char bytes[8];
    if (read(fd, bytes, sizeof(bytes)) != 6 || memcmp(bytes, "second", 6)) {
        fputs("wrong data on detached descriptor\n", stderr); return 1;
    }
    if (fsync(dir)) { perror("sync changed root"); return 1; }
    return close(fd) || close(dir);
}

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    if (!strcmp(argv[1], "--unlink-and-sync")) return unlink_and_sync();
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY);
    if (fd < 0) { perror("open directory"); return 1; }
    if (fsync(fd) || fdatasync(fd)) { perror("sync directory"); return 1; }
    /* Open the stream after syncing: libc has not buffered any names. */
    DIR *dir = fdopendir(fd);
    if (!dir) { perror("fdopendir"); return 1; }
    const char *names[] = {".", "..", "other", "records"};
    long cookies[4];
    for (unsigned i = 0; i < 4; ++i) {
        struct dirent *entry = readdir(dir);
        if (!entry || strcmp(entry->d_name, names[i])) return 1;
        cookies[i] = telldir(dir);
        if (cookies[i] < 0) return 1;
    }
    errno = 0;
    if (readdir(dir) || errno) return 1;
    /* The canonical root uses row indices. A cookie beyond this stream's
       end must not masquerade as EOF, even after libc discarded its buffer. */
    seekdir(dir, cookies[3] + 1);
    errno = 0;
    if (readdir(dir) || errno != EINVAL) return 1;
    seekdir(dir, cookies[1]);
    for (unsigned i = 2; i < 4; ++i) {
        struct dirent *entry = readdir(dir);
        if (!entry || strcmp(entry->d_name, names[i])) return 1;
    }
    errno = 0;
    if (readdir(dir) || errno) return 1;
    return closedir(dir) != 0;
}
