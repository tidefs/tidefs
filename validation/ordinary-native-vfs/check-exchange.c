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
#define CK(v) do { if (!(v)) { fprintf(stderr, "exchange:%d: %s (%s)\n", __LINE__, #v, strerror(errno)); exit(1); } } while (0)

static int opened(int base, const char *path, int flags)
{
    int fd = openat(base, path, O_NOFOLLOW | flags, 0600);
    CK(fd >= 0);
    return fd;
}

static uintmax_t ino(int fd, nlink_t links, int type)
{
    struct stat s;
    CK(fstat(fd, &s) == 0 && s.st_nlink == links);
    CK(type == 1 ? S_ISDIR(s.st_mode) : type == 2 ? S_ISLNK(s.st_mode) : S_ISREG(s.st_mode));
    return s.st_ino;
}

static void exact(int fd, const char *want)
{
    char buf[64];
    CK(pread(fd, buf, sizeof(buf), 0) == (ssize_t)strlen(want));
    CK(!memcmp(buf, want, strlen(want)));
}

static void create(int base, const char *path, const char *bytes)
{
    int fd = opened(base, path, O_CREAT | O_EXCL | O_RDWR);
    CK(write(fd, bytes, strlen(bytes)) == (ssize_t)strlen(bytes));
    CK(fsync(fd) == 0 && close(fd) == 0);
}

static int object(int base, const char *name, int type)
{
    return opened(base, name, type == 2 ? O_PATH : O_RDONLY | (type ? O_DIRECTORY : 0));
}

static void seed_object(int base, const char *name, int type, const char *bytes)
{
    if (!type) { create(base, name, bytes); return; }
    if (type == 2) { CK(symlinkat(bytes, base, name) == 0); return; }
    CK(mkdirat(base, name, 0755) == 0);
    int fd = object(base, name, 1);
    CK(mkdirat(fd, "sub", 0755) == 0);
    int sub = object(fd, "sub", 1);
    create(sub, "data", bytes);
    CK(fsync(sub) == 0 && close(sub) == 0 && fsync(fd) == 0 && close(fd) == 0);
}

static void verify(int fd, uintmax_t expected, int type, uintmax_t parent, nlink_t links, const char *bytes)
{
    CK(ino(fd, type == 1 ? 3 : 1, type) == expected);
    if (type == 2) {
        char buf[64]; CK(readlinkat(fd, "", buf, sizeof(buf)) == (ssize_t)strlen(bytes));
        CK(!memcmp(buf, bytes, strlen(bytes))); return;
    }
    if (!type) { exact(fd, bytes); return; }
    int back = object(fd, "..", 1), sub = object(fd, "sub", 1);
    int back_sub = object(sub, "..", 1), data = object(sub, "data", 0);
    CK(ino(back, links, 1) == parent && ino(back_sub, 3, 1) == expected);
    exact(data, bytes);
    CK(close(data) == 0 && close(back_sub) == 0 && close(sub) == 0 && close(back) == 0);
}

static void check_pair(int left, int right, int across, int swapped, int adir, int bdir,
                       int a, int b, uintmax_t ai, uintmax_t bi, uintmax_t li, uintmax_t ri)
{
    int da = adir == 1, db = bdir == 1;
    nlink_t lc = 3 + (across ? (swapped ? db : da) : da + db);
    nlink_t rc = 2 + (across ? (swapped ? da : db) : 0);
    CK(ino(left, lc, 1) == li && ino(right, rc, 1) == ri);
    int pa = swapped && across ? right : left, pb = !swapped && across ? right : left;
    const char *an = swapped ? "b" : "a", *bn = swapped ? "a" : "b";
    int aa = object(pa, an, adir), bb = object(pb, bn, bdir);
    CK(ino(aa, adir == 1 ? 3 : 1, adir) == ai && ino(bb, bdir == 1 ? 3 : 1, bdir) == bi);
    CK(close(aa) == 0 && close(bb) == 0);
    verify(a, ai, adir, pa == right ? ri : li, pa == right ? rc : lc, "alpha");
    verify(b, bi, bdir, pb == right ? ri : li, pb == right ? rc : lc, "beta");
}

static void fillers(int dir, int seed)
{
    char name[192]; memset(name, 'x', sizeof(name)); name[190] = 0; name[0] = 'a';
    for (int i = 0; i < 10; i++) {
        name[1] = '0' + i;
        if (seed) { int fd = opened(dir, name, O_CREAT | O_EXCL | O_RDWR); CK(close(fd) == 0); }
        else { int fd = object(dir, name, 0); exact(fd, ""); CK(close(fd) == 0); }
    }
}

int main(int argc, char **argv)
{
    CK(argc == 3 && chdir(argv[2]) == 0);
    const char *cross = getenv("CROSS"), *shape = getenv("SHAPE"), *mode = argv[1], *index = getenv("INDEX");
    CK(cross && (!strcmp(cross, "0") || !strcmp(cross, "1")));
    CK(shape && (!strcmp(shape, "rr") || !strcmp(shape, "dr") || !strcmp(shape, "dd") || !strcmp(shape, "rs")));
    CK(index && (!strcmp(index, "0") || !strcmp(index, "1")));
    int across = *cross == '1', adir = shape[0] == 'd', bdir = shape[1] == 's' ? 2 : shape[1] == 'd';
    int da = adir == 1, db = bdir == 1;
    int seed = !strcmp(mode, "seed"), gone = !strcmp(mode, "coldnew");
    int old = !strcmp(mode, "coldold"), fault = !strcmp(mode, "fault"), live = !strcmp(mode, "live");
    CK(seed || old || gone || fault || live);
    if (seed) CK(mkdir("left", 0755) == 0 && mkdir("right", 0755) == 0);
    int l = object(AT_FDCWD, "left", 1), r = object(AT_FDCWD, "right", 1);
    int dest = across ? r : l;
    if (*index == '1') { fillers(l, seed); fillers(r, seed); }
    if (seed) {
        CK(mkdirat(l, "cycle", 0755) == 0);
        int cycle = object(l, "cycle", 1);
        CK(mkdirat(cycle, "child", 0755) == 0);
        int child = object(cycle, "child", 1);
        CK(fsync(child) == 0 && close(child) == 0 && fsync(cycle) == 0 && close(cycle) == 0);
        seed_object(l, "a", adir, "alpha");
        seed_object(dest, "b", bdir, "beta");
        create(r, "guard", "guard");
        CK(linkat(r, "guard", l, "alias", 0) == 0);
        int root = object(AT_FDCWD, ".", 1);
        CK(fsync(l) == 0 && fsync(r) == 0 && fsync(root) == 0 && close(root) == 0);
        puts("HELD:seed"); return 0;
    }
    nlink_t lc = 3 + (across ? (gone ? db : da) : da + db);
    nlink_t rc = 2 + (across ? (gone ? da : db) : 0);
    uintmax_t li = ino(l, lc, 1), ri = ino(r, rc, 1);
    int a = object(gone ? dest : l, gone ? "b" : "a", adir);
    int b = object(gone ? l : dest, gone ? "a" : "b", bdir);
    int guard = object(r, "guard", 0);
    uintmax_t ai = ino(a, adir == 1 ? 3 : 1, adir), bi = ino(b, bdir == 1 ? 3 : 1, bdir), gi = ino(guard, 2, 0);
    int alias = object(l, "alias", 0); CK(ino(alias, 2, 0) == gi);
    CK(ai != bi && ai != gi && bi != gi && li != ri);
    exact(guard, "guard");
    check_pair(l, r, across, gone, adir, bdir, a, b, ai, bi, li, ri);
    if (old || gone) {
        printf("HELD:%s a=%" PRIuMAX " b=%" PRIuMAX " guard=%" PRIuMAX "\n", old ? "old" : "cold", ai, bi, gi);
        return 0;
    }
    CK(renameat2(l, "a", dest, "missing", RENAME_EXCHANGE) == -1 && errno == ENOENT);
    CK(renameat2(l, "cycle", l, "cycle/child", RENAME_EXCHANGE) == -1 && errno == EINVAL);
    CK(renameat2(l, "cycle/child", l, "cycle", RENAME_EXCHANGE) == -1 && errno == EINVAL);
    CK(renameat2(l, "a", dest, "b", RENAME_NOREPLACE) == -1 && errno == EEXIST);
    CK(renameat2(l, "alias", r, "guard", RENAME_EXCHANGE) == 0);
    CK(ino(alias, 2, 0) == gi && ino(guard, 2, 0) == gi);
    check_pair(l, r, across, 0, adir, bdir, a, b, ai, bi, li, ri);
    int marker = opened(AT_FDCWD, "/dev/ttyS1", O_WRONLY | O_NOCTTY);
    CK(dprintf(marker, "QA:negative-done\n") > 0);
    char line[16]; CK(fgets(line, sizeof(line), stdin) && !strcmp(line, "edit\n"));
    if (fault) {
        CK(renameat2(l, "a", dest, "b", RENAME_EXCHANGE) == -1 && errno == EIO);
        struct stat st; CK(fstat(a, &st) == -1 && errno == EIO);
        CK(fstat(guard, &st) == -1 && errno == EIO);
        CK(fsync(l) == -1 && errno == EIO && fsync(r) == -1 && errno == EIO);
    } else {
        CK(renameat2(l, "a", dest, "b", RENAME_EXCHANGE) == 0 && fsync(l) == 0 && fsync(r) == 0);
        check_pair(l, r, across, 1, adir, bdir, a, b, ai, bi, li, ri);
        exact(guard, "guard");
    }
    CK(dprintf(marker, "HELD:%s a=%" PRIuMAX " b=%" PRIuMAX " guard=%" PRIuMAX "\n", mode, ai, bi, gi) > 0);
    CK(fflush(stdout) == 0 && dprintf(marker, "QA:%s-done\n", mode) > 0);
    for (;;) pause();
}
