/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
static unsigned char expected[3 * 128 * 1024 + 19], got[sizeof expected];
static void check(int ok, const char *why) { if (!ok) { perror(why); exit(1); } }
static int number(int ret) { return ret < 0 ? errno : 0; }
int main(int argc, char **argv) {
    check(argc == 2, "mode");
    struct stat st; const char *first = "/mnt/payload";
    int ending = !strcmp(argv[1], "cold");
    uint32_t v = 517;
    for (size_t i = 0; i < sizeof expected; ++i) { v = v * 1664525u + 1013904223u; expected[i] = v >> 24; }
    int fd = open(first, ending ? O_RDONLY : O_RDWR | O_CREAT | O_EXCL, 0640);
    check(fd >= 0 && !fstat(fd, &st), "payload inode");
    if (ending) {
        char tmp[64]; int info = open("/case/custody", O_RDONLY);
        check(info >= 0, "read inode evidence");
        ssize_t n = read(info, tmp, sizeof tmp - 1);
        check(n > 0, "read inode evidence"); tmp[n] = 0;
        check(strtoumax(tmp, NULL, 10) == st.st_ino && st.st_size == sizeof expected, "cold inode and size");
        check(pread(fd, got, sizeof got, 0) == sizeof got && !memcmp(got, expected, sizeof got), "cold payload bytes");
        int present = access("/mnt/refused", F_OK);
        check(present == 0 || errno == ENOENT, "read post-error metadata");
        printf("SYNCFS-POST-ERROR-NAME-COLD=%s\n", present == 0 ? "present" : "absent");
        puts("SYNCFS-EXACT-COLD"); return 0;
    }
    int info = open("/case/custody", O_WRONLY | O_CREAT | O_EXCL, 0600);
    check(info >= 0 && dprintf(info, "%ju\n", (uintmax_t) st.st_ino) > 0 && fsync(info) == 0 && close(info) == 0, "record inode");
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY); check(dir >= 0, "open directory");
    check(pwrite(fd, expected, sizeof expected, 0) == sizeof expected, "buffered payload write");
    puts("SYNCFS-START"); fflush(stdout);
    int whole = number(syncfs(dir)); printf("SYNCFS-RESULT %d\n", whole); fflush(stdout);
    if (whole) {
        int dirsync = number(fsync(dir)), filesync = number(fsync(fd));
        int new_fd = open("/mnt/refused", O_RDWR | O_CREAT | O_EXCL, 0600);
        int create = number(new_fd);
        int repeat = number(syncfs(dir));
        printf("SYNCFS-AFTER dir=%d file=%d create=%d repeat=%d\n", dirsync, filesync, create, repeat);
    }
    puts("SYNCFS-READY-FOR-CUT"); fflush(stdout);
    for (;;) pause();
}
