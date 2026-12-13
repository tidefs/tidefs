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

#define expect(x) do { if (!(x)) { perror(#x); return 1; } } while (0)

static int payload(int fd)
{
    const char expected[] = "cross parent durable bytes\n";
    char buf[64];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    return n == sizeof(expected) - 1 && memcmp(buf, expected, n) == 0;
}

static int original_victim(int fd, struct stat *st, nlink_t links)
{
    const char expected[] = "displaced victim bytes\n";
    char buf[64];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    return n == sizeof(expected) - 1 && memcmp(buf, expected, n) == 0 &&
        fstat(fd, st) == 0 && (st->st_mode & 0777) == 0604 && st->st_nlink == links;
}

static int advanced(struct timespec a, struct timespec b)
{
    return a.tv_sec > b.tv_sec || (a.tv_sec == b.tv_sec && a.tv_nsec > b.tv_nsec);
}

int main(int argc, char **argv)
{
    struct stat pa, pb, a, b, file, moved, tmp, old_victim;
    if (argc != 4 || chdir(argv[2])) return 2;
    int replace = !strcmp(argv[3], "1"), victim = -1;
    const char *phase = argv[1];
    int live = !strcmp(phase, "crosslive"), fault = !strcmp(phase, "crossfault");
    int after = !strcmp(phase, "crossnew");
    int da = open("a", O_DIRECTORY | O_RDONLY), db = open("b", O_DIRECTORY | O_RDONLY);
    int held = open(after ? "b/destination" : "a/source", O_RDONLY);
    expect(da >= 0 && db >= 0 && held >= 0 && payload(held));
    expect(fstat(held, &file) == 0 && (file.st_mode & 0777) == 0640 && file.st_nlink == 1);
    expect(fstat(da, &pa) == 0 && fstat(db, &pb) == 0 && pa.st_ino != pb.st_ino);
    expect(fstatat(da, "sentinel", &tmp, 0) == 0 && (tmp.st_mode & 0777) == 0601);
    expect(fstatat(db, "sentinel", &tmp, 0) == 0 && (tmp.st_mode & 0777) == 0602);
    if (replace && !after) {
        victim = openat(db, "destination", O_RDONLY);
        expect(victim >= 0 && original_victim(victim, &old_victim, 1));
        expect(old_victim.st_ino != file.st_ino);
        fprintf(stderr, "M3:cross-victim=%ju\n", (uintmax_t)old_victim.st_ino);
    }
    if (live || fault) {
        const char *occupied = replace ? "destination" : "sentinel";
        expect(renameat2(da, "source", db, occupied, RENAME_NOREPLACE) == -1 && errno == EEXIST);
        int rc = renameat(da, "source", db, "destination"), err = rc < 0 ? errno : 0;
        fprintf(stderr, "M3:cross-rename rc=%d errno=%d\n", rc, err);
        if (fault) {
            expect(rc == -1 && (err == EIO || err == EUCLEAN));
            expect(fsync(da) == -1 && errno == EIO);
            expect(fsync(db) == -1 && errno == EIO);
            return 0;
        }
        expect(rc == 0 && payload(held));
        expect(fstat(da, &a) == 0 && fstat(db, &b) == 0);
        expect(pa.st_size == a.st_size + 1 && pb.st_size + !replace == b.st_size);
        if (replace) {
            expect(original_victim(victim, &tmp, 0) && tmp.st_ino == old_victim.st_ino);
            fputs("M3:cross-victim-pin-verified\n", stderr);
        }
        expect(pa.st_nlink == a.st_nlink && pb.st_nlink == b.st_nlink);
        expect(advanced(a.st_mtim, pa.st_mtim) && advanced(b.st_mtim, pb.st_mtim));
        expect(advanced(a.st_ctim, pa.st_ctim) && advanced(b.st_ctim, pb.st_ctim));
        after = 1;
    }
    if (after || !replace)
        expect(fstatat(after ? da : db, after ? "source" : "destination", &tmp, 0) == -1 && errno == ENOENT);
    expect(fstatat(after ? db : da, after ? "destination" : "source", &moved, 0) == 0);
    expect(moved.st_ino == file.st_ino && moved.st_nlink == 1);
    fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)file.st_ino);
    return 0;
}
