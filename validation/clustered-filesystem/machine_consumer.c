// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define SOURCE "/mnt/source"
#define DEST "/mnt/destination"
static const char pattern[] = "canonical filesystem seed contents";

static const char patch[] = "QUORUM";
#define AT 7

static int content(int fd, int overwritten)
{
    char buf[(sizeof(pattern) - 1) * 13 + 1], expected[sizeof(buf) - 1];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    if (n != (ssize_t)sizeof(expected))
        return -1;
    for (size_t i = 0; i < 13; i++)
        memcpy(expected + i * (sizeof(pattern) - 1), pattern, sizeof(pattern) - 1);
    if (overwritten)
        memcpy(expected + AT, patch, sizeof(patch) - 1);
    return memcmp(buf, expected, sizeof(expected));
}

static int after_edit(int prior, int overwrite)
{
    struct stat a, b;
    int fd = open(overwrite ? SOURCE : DEST, O_RDONLY);
    if (fd < 0 || fstat(fd, &a) || content(fd, overwrite))
        return -1;
    if (prior >= 0 && (content(prior, overwrite) || fstat(prior, &b) || a.st_ino != b.st_ino))
        return -1;
    if (close(fd) || stat(overwrite ? DEST : SOURCE, &b) != -1 || errno != ENOENT)
        return -1;
    return 0;
}

static int require_command(const char *want)
{
    char cmd[64];
    return fgets(cmd, sizeof(cmd), stdin) && !strcmp(cmd, want) ? 0 : -1;
}

static void marker(const char *msg)
{
    puts(msg);
    fflush(stdout);
}

int main(int argc, char **argv)
{
    if (argc < 2 || argc > 3)
        return 2;
    int overwrite = argc == 3 && !strcmp(argv[2], "overwrite");
    if (!strcmp(argv[1], "replacement")) {
        if (after_edit(-1, overwrite))
            return 3;
        marker("FS-REPLACEMENT-EXACT");
        return 0;
    }
    int lost = !strcmp(argv[1], "lost");
    if (!lost && strcmp(argv[1], "first"))
        return 4;
    int fd = open(SOURCE, overwrite ? O_RDWR : O_RDONLY);
    if (fd < 0 || content(fd, 0))
        return 5;
    marker("FS-READY-WRITE");
    if (require_command("MUTATE\n"))
        return 6;
    ssize_t result = overwrite ? pwrite(fd, patch, sizeof(patch) - 1, AT) : rename(SOURCE, DEST);
    if (lost) {
        char byte;
        if (result != -1 || errno != EIO || pread(fd, &byte, 1, 0) != -1 || errno != EIO)
            return 9;
        marker("FS-EDIT-REPLY-LOST");
    } else {
        if (result != (overwrite ? (ssize_t)sizeof(patch) - 1 : 0) || fsync(fd))
            return 6;
        marker("FS-ACKED-EDIT");
    }
    if (require_command("CHECK\n") || fsync(fd) || after_edit(fd, overwrite))
        return 7;
    marker("FS-SURVIVING-QUORUM-EXACT");
    if (require_command("CHECK\n") || after_edit(fd, overwrite) || fsync(fd) || close(fd))
        return 8;
    marker("FS-COLD-QUORUM-EXACT");
    return 0;
}
