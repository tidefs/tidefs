/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CK(v) do { if (!(v)) { fprintf(stderr, "truncate:%d: %s (%s)\n", __LINE__, #v, strerror(errno)); exit(1); } } while (0)
enum { PREV = 8192, NEXT = 233, GRAIN = 131072, WIDE = 3 * GRAIN + 19, EXTENDED = 4 * GRAIN + 17 };
static unsigned char old[EXTENDED], next[NEXT], buf[EXTENDED];
static const unsigned char guard_bytes[] = "unrelated owner data\n";

static int getfd(const char *p, int flags)
{
    int fd = open(p, flags | O_CLOEXEC, 0640);
    CK(fd >= 0);
    return fd;
}

static ino_t file(int fd, const unsigned char *data, size_t n, unsigned int links)
{
    struct stat s;
    CK(fstat(fd, &s) == 0 && S_ISREG(s.st_mode) && s.st_size == (off_t)n);
    CK(s.st_nlink == links && (s.st_mode & 0777) == 0640);
    CK(pread(fd, buf, n, 0) == (ssize_t)n && memcmp(buf, data, n) == 0);
    CK(pread(fd, buf, 1, n) == 0);
    return s.st_ino;
}

static int compare(struct timespec a, struct timespec b)
{
    if (a.tv_sec != b.tv_sec) return a.tv_sec < b.tv_sec ? -1 : 1;
    return (a.tv_nsec > b.tv_nsec) - (a.tv_nsec < b.tv_nsec);
}

static void refused_operations(int alias)
{
    CK(ftruncate(alias, 0) < 0 && errno == EINVAL);
    pid_t pid = fork();
    CK(pid >= 0);
    if (!pid) {
        CK(setgid(65534) == 0 && setuid(65534) == 0);
        CK(open("alias", O_RDONLY | O_TRUNC | O_CLOEXEC) < 0 && errno == EACCES);
        _exit(0);
    }
    int status;
    CK(waitpid(pid, &status, 0) == pid && WIFEXITED(status) && WEXITSTATUS(status) == 0);
}

static void marker(const char *mode, int err, ino_t ino, ino_t guard)
{
    int log = getfd("/dev/ttyS1", O_WRONLY | O_NOCTTY);
    CK(dprintf(log, "LENGTH:%s errno=%d inode=%ju guard=%ju\n", mode, err,
               (uintmax_t)ino, (uintmax_t)guard) > 0);
    CK(close(log) == 0);
}

/* An independent byte oracle scans the full hole, including the zero
 * padding inside the first materialized grain. */
static unsigned char payload[GRAIN];
static void sparse_read(int fd, off_t start, size_t count)
{
    const off_t eof = count ? start + (off_t)count : 0;
    struct stat st;
    CK(fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && st.st_size == eof);
    CK(st.st_nlink == 2 && (st.st_mode & 0777) == 0640);
    CK(st.st_blocks == (blkcnt_t)(count ? (start % GRAIN + count + 511) / 512 : 0));
    for (off_t at = 0; at < eof;) {
        const size_t n = eof - at > 32*1024 ? 32*1024 : (size_t)(eof - at);
        CK(pread(fd, buf, n, at) == (ssize_t)n);
        for (size_t i = 0; i < n; i++) {
            off_t pos = at + (off_t)i;
            CK(buf[i] == (pos < start ? 0 : payload[pos - start]));
        }
        at += n;
    }
    CK(pread(fd, buf, 1, eof) == 0);
}

static void sparse_first(const char *op, const char *mode)
{
    int probe = !strcmp(op, "sparseprobe"), seeded = !strcmp(op, "sparseseeded");
    CK(probe || seeded || !strcmp(op, "sparsesplit"));
    const off_t start = probe ? 1638400 : seeded ? 9811781 : 7 * GRAIN - 13;
    const size_t count = probe ? 51200 : seeded ? 512 : GRAIN;
    for (size_t i = 0; i < count; i++) payload[i] = 1 + (i*37 + i/521) % 251;
    if (!strcmp(mode, "seed")) {
        int a = getfd("target", O_WRONLY | O_CREAT | O_EXCL);
        int g = getfd("guard", O_WRONLY | O_CREAT | O_EXCL);
        CK(close(a) == 0 && link("target", "alias") == 0);
        CK(write(g, guard_bytes, sizeof guard_bytes) == sizeof guard_bytes && close(g) == 0);
        return;
    }
    int ack = !strcmp(mode, "ack"), fault = !strcmp(mode, "fault"), refuse = !strcmp(mode, "refuse");
    int edit = ack || fault || refuse, before = !strcmp(mode, "coldold");
    int a = getfd("target", edit ? O_RDWR : O_RDONLY), alias = getfd("alias", O_RDONLY);
    int g = getfd("guard", O_RDONLY);
    ino_t guard = file(g, guard_bytes, sizeof guard_bytes, 1);
    struct stat pre, post, linked;
    CK(fstat(a, &pre) == 0 && fstat(alias, &linked) == 0 && pre.st_ino == linked.st_ino);
    int err = 0;
    if (edit) {
        sparse_read(a, start, 0);
        sparse_read(alias, start, 0);
        CK(lseek(a, seeded ? start : 37, SEEK_SET) == (seeded ? start : 37));
        struct statx one, two;
        CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &one) == 0 && (one.stx_mask & STATX_BTIME));
        ssize_t result = seeded ? write(a, payload, count) : pwrite(a, payload, count, start);
        if (fault) {
            CK(result < 0 && errno == EIO);
            CK(fstat(a, &post) < 0 && errno == EIO);
            CK(pread(alias, buf, 1, 0) < 0 && errno == EIO);
            err = EIO;
        } else {
            if (refuse) { CK(result < 0 && errno == EOPNOTSUPP); err = EOPNOTSUPP; }
            else CK(result == (ssize_t)count);
            sparse_read(a, start, ack ? count : 0);
            sparse_read(alias, start, ack ? count : 0);
            CK(fstat(a, &post) == 0 && post.st_ino == pre.st_ino);
            CK(post.st_uid == pre.st_uid && post.st_gid == pre.st_gid);
            CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &two) == 0 && (two.stx_mask & STATX_BTIME));
            CK(one.stx_btime.tv_sec == two.stx_btime.tv_sec && one.stx_btime.tv_nsec == two.stx_btime.tv_nsec);
            if (refuse) CK(compare(pre.st_mtim, post.st_mtim) == 0 && compare(pre.st_ctim, post.st_ctim) == 0);
            CK(lseek(a, 0, SEEK_CUR) == (seeded ? start + (ack ? (off_t)count : 0) : 37));
        }
    } else {
        CK(before || !strcmp(mode, "repair") || !strcmp(mode, "coldnew"));
        sparse_read(a, start, before ? 0 : count);
        sparse_read(alias, start, before ? 0 : count);
        if (strcmp(mode, "repair")) CK(truncate("alias", 0) < 0 && errno == EROFS);
    }
    if (!fault) CK(file(g, guard_bytes, sizeof guard_bytes, 1) == guard);
    marker(mode, err, pre.st_ino, guard);
    CK(close(g) == 0 && close(alias) == 0 && close(a) == 0);
}

/* Start from the first native sparse write, not a FUSE substitute. The
 * cross-grain seed exposes a nonzero first row index and a retained row. */
static void sparse_resize_view(int fd, off_t start, size_t count, off_t eof)
{
    const off_t data_end = start + (off_t)count;
    struct stat s;
    CK(fstat(fd, &s) == 0 && S_ISREG(s.st_mode) && s.st_size == eof);
    CK(s.st_nlink == 2 && (s.st_mode & 0777) == 0640);
    const off_t first = start / GRAIN * GRAIN;
    const off_t kept = eof < data_end ? eof : data_end;
    CK(s.st_blocks == (kept > first ? (kept - first + 511) / 512 : 0));
    for (off_t at = 0; at < eof;) {
        const size_t n = eof - at > 32*1024 ? 32*1024 : (size_t)(eof - at);
        CK(pread(fd, buf, n, at) == (ssize_t)n);
        for (size_t i = 0; i < n; i++) {
            off_t pos = at + (off_t)i;
            CK(buf[i] == (pos < start || pos >= data_end ? 0 : payload[pos - start]));
        }
        at += n;
    }
    CK(pread(fd, buf, 1, eof) == 0);
}

static void sparse_resize(const char *op, const char *mode)
{
    const int through = !strcmp(op, "cliprow"), allhole = !strcmp(op, "holeextend");
    CK(through || allhole || !strcmp(op, "cuthole"));
    const off_t start = through ? 7 * GRAIN - 13 : 9811781;
    const size_t count = through ? GRAIN : 512;
    const off_t prior = allhole ? 4908378 : start + (off_t)count;
    const off_t cut = through ? 7 * GRAIN + 317 : allhole ? 4908378 + 4 * GRAIN + 17 : 4908378;
    for (size_t i = 0; i < count; i++) payload[i] = 1 + (i*37 + i/521) % 251;
    if (!strcmp(mode, "seed")) {
        int a = getfd("target", O_RDWR | O_CREAT | O_EXCL);
        int g = getfd("guard", O_WRONLY | O_CREAT | O_EXCL);
        CK(link("target", "alias") == 0);
        CK(lseek(a, start, SEEK_SET) == start && write(a, payload, count) == (ssize_t)count);
        if (allhole) CK(ftruncate(a, prior) == 0);
        CK(fsync(a) == 0 && close(a) == 0);
        CK(write(g, guard_bytes, sizeof guard_bytes) == sizeof guard_bytes && close(g) == 0);
        return;
    }
    const int ack = !strcmp(mode, "ack"), fault = !strcmp(mode, "fault"), refuse = !strcmp(mode, "refuse");
    const int edit = ack || fault || refuse, oldview = !strcmp(mode, "coldold");
    int a = getfd("target", edit ? O_RDWR : O_RDONLY), alias = getfd("alias", O_RDONLY);
    int g = getfd("guard", O_RDONLY);
    ino_t guard = file(g, guard_bytes, sizeof guard_bytes, 1);
    struct stat pre, post, linked;
    CK(fstat(a, &pre) == 0 && fstat(alias, &linked) == 0 && pre.st_ino == linked.st_ino);
    int err = 0;
    if (edit) {
        sparse_resize_view(a, start, count, prior);
        sparse_resize_view(alias, start, count, prior);
        CK(lseek(a, 37, SEEK_SET) == 37);
        struct statx one, two;
        CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &one) == 0 && (one.stx_mask & STATX_BTIME));
        int rc = ftruncate(a, cut);
        if (fault) {
            CK(rc < 0 && errno == EIO);
            CK(fstat(a, &post) < 0 && errno == EIO);
            CK(pread(alias, buf, 1, 0) < 0 && errno == EIO);
            err = EIO;
        } else {
            if (refuse) { CK(rc < 0 && errno == EOPNOTSUPP); err = EOPNOTSUPP; }
            else CK(rc == 0);
            sparse_resize_view(a, start, count, ack ? cut : prior);
            sparse_resize_view(alias, start, count, ack ? cut : prior);
            CK(fstat(a, &post) == 0 && post.st_ino == pre.st_ino);
            CK(post.st_uid == pre.st_uid && post.st_gid == pre.st_gid);
            CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &two) == 0 && (two.stx_mask & STATX_BTIME));
            CK(one.stx_btime.tv_sec == two.stx_btime.tv_sec && one.stx_btime.tv_nsec == two.stx_btime.tv_nsec);
            if (refuse) CK(compare(pre.st_mtim, post.st_mtim) == 0 && compare(pre.st_ctim, post.st_ctim) == 0);
            CK(lseek(a, 0, SEEK_CUR) == 37);
        }
    } else {
        CK(oldview || !strcmp(mode, "repair") || !strcmp(mode, "coldnew"));
        sparse_resize_view(a, start, count, oldview ? prior : cut);
        sparse_resize_view(alias, start, count, oldview ? prior : cut);
        if (strcmp(mode, "repair")) CK(truncate("alias", 0) < 0 && errno == EROFS);
    }
    if (!fault) CK(file(g, guard_bytes, sizeof guard_bytes, 1) == guard);
    marker(mode, err, pre.st_ino, guard);
    CK(close(g) == 0 && close(alias) == 0 && close(a) == 0);
}

static void hole_write_view(int fd, off_t start, size_t count, off_t eof)
{
    const off_t end = start + (off_t)count;
    struct stat s;
    CK(fstat(fd, &s) == 0 && S_ISREG(s.st_mode) && s.st_size == eof);
    CK(s.st_nlink == 2 && (s.st_mode & 0777) == 0640);
    blkcnt_t blocks = 0;
    if (count) {
        off_t lo = start / GRAIN * GRAIN;
        off_t hi = (end - 1) / GRAIN * GRAIN + GRAIN;
        if (hi > eof) hi = eof;
        blocks = (hi - lo + 511) / 512;
    }
    CK(s.st_blocks == blocks);
    for (off_t at = 0; at < eof;) {
        const size_t n = eof - at > 32*1024 ? 32*1024 : (size_t)(eof - at);
        CK(pread(fd, buf, n, at) == (ssize_t)n);
        for (size_t i = 0; i < n; i++) {
            off_t pos = at + (off_t)i;
            CK(buf[i] == (pos < start || pos >= end ? 0 : payload[pos - start]));
        }
        at += n;
    }
    CK(pread(fd, buf, 1, eof) == 0);
}

static void hole_write(const char *op, const char *mode)
{
    const int replay = !strcmp(op, "holewriteseed"), split = !strcmp(op, "holewritesplit");
    CK(replay || split || !strcmp(op, "holewriteextend"));
    const off_t prior = replay ? 166321601 : split ? 7 * GRAIN + 19 : 6 * GRAIN + 119;
    const off_t start = replay ? 53220604 : split ? 4 * GRAIN - 7 : prior - 19;
    const size_t count = replay ? 512 : split ? 17 : 57;
    const off_t eof = replay || split ? prior : start + (off_t)count;
    if (!strcmp(mode, "seed")) {
        const off_t displaced = replay ? 245400011 : 10 * GRAIN + 17;
        int a = getfd("target", O_RDWR | O_CREAT | O_EXCL);
        int g = getfd("guard", O_WRONLY | O_CREAT | O_EXCL);
        CK(link("target", "alias") == 0);
        payload[0] = 123;
        if (replay) {
            long pos = displaced;
            memcpy(payload, &pos, sizeof pos);
            memcpy(payload + 256, &pos, sizeof pos);
        }
        CK(lseek(a, displaced, SEEK_SET) == displaced && write(a, payload, 512) == 512);
        CK(ftruncate(a, prior) == 0 && fsync(a) == 0 && close(a) == 0);
        CK(write(g, guard_bytes, sizeof guard_bytes) == sizeof guard_bytes && close(g) == 0);
        return;
    }
    if (replay) {
        long pos = start;
        memcpy(payload, &pos, sizeof pos);
        memcpy(payload + 256, &pos, sizeof pos);
    } else if (!split) {
        /* The extending write ends in zeros; replay must carry the EOF anchor. */
        payload[3] = 171;
    }
    const int ack = !strcmp(mode, "ack"), fault = !strcmp(mode, "fault"), refuse = !strcmp(mode, "refuse");
    const int edit = ack || fault || refuse, oldview = !strcmp(mode, "coldold");
    int a = getfd("target", edit ? O_RDWR : O_RDONLY), alias = getfd("alias", O_RDONLY);
    int g = getfd("guard", O_RDONLY);
    ino_t guard = file(g, guard_bytes, sizeof guard_bytes, 1);
    struct stat pre, post, linked;
    CK(fstat(a, &pre) == 0 && fstat(alias, &linked) == 0 && pre.st_ino == linked.st_ino);
    int err = 0;
    if (edit) {
        hole_write_view(a, start, 0, prior);
        CK(lseek(a, replay ? start : 37, SEEK_SET) == (replay ? start : 37));
        struct statx one, two;
        CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &one) == 0 && (one.stx_mask & STATX_BTIME));
        ssize_t result = replay ? write(a, payload, count) : pwrite(a, payload, count, start);
        if (fault) {
            CK(result < 0 && errno == EIO);
            CK(fstat(a, &post) < 0 && errno == EIO);
            CK(pread(alias, buf, 1, 0) < 0 && errno == EIO);
            err = EIO;
        } else {
            if (refuse) { CK(result < 0 && errno == EOPNOTSUPP); err = EOPNOTSUPP; }
            else CK(result == (ssize_t)count);
            hole_write_view(a, start, ack ? count : 0, ack ? eof : prior);
            hole_write_view(alias, start, ack ? count : 0, ack ? eof : prior);
            CK(fstat(a, &post) == 0 && post.st_ino == pre.st_ino);
            CK(post.st_uid == pre.st_uid && post.st_gid == pre.st_gid);
            CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &two) == 0 && (two.stx_mask & STATX_BTIME));
            CK(one.stx_btime.tv_sec == two.stx_btime.tv_sec && one.stx_btime.tv_nsec == two.stx_btime.tv_nsec);
            if (refuse) CK(compare(pre.st_mtim, post.st_mtim) == 0 && compare(pre.st_ctim, post.st_ctim) == 0);
            CK(lseek(a, 0, SEEK_CUR) == (replay ? start + (ack ? (off_t)count : 0) : 37));
        }
    } else {
        CK(oldview || !strcmp(mode, "repair") || !strcmp(mode, "coldnew"));
        hole_write_view(a, start, oldview ? 0 : count, oldview ? prior : eof);
        hole_write_view(alias, start, oldview ? 0 : count, oldview ? prior : eof);
        if (strcmp(mode, "repair")) CK(truncate("alias", 0) < 0 && errno == EROFS);
    }
    if (!fault) CK(file(g, guard_bytes, sizeof guard_bytes, 1) == guard);
    marker(mode, err, pre.st_ino, guard);
    CK(close(g) == 0 && close(alias) == 0 && close(a) == 0);
}

int main(int argc, char **argv)
{
    const char *op = getenv("LENGTH_OP");
    CK(argc == 2 && op && chdir("/child") == 0);
    const char *mode = argv[1];
    if (!strcmp(op, "cuthole") || !strcmp(op, "cliprow") || !strcmp(op, "holeextend")) {
        sparse_resize(op, mode);
        return 0;
    }
    if (!strncmp(op, "holewrite", 9)) {
        hole_write(op, mode);
        return 0;
    }
    if (!strncmp(op, "sparse", 6)) {
        sparse_first(op, mode);
        return 0;
    }
    const int shrink = !strcmp(op, "aligned") || !strcmp(op, "unaligned");
    const int extend = !strncmp(op, "ext", 3);
    const int extalign = !strcmp(op, "extalign"), extagain = !strcmp(op, "extagain");
    const size_t former = extend ? (extalign ? 2 * GRAIN : extagain ? GRAIN + 317 : 2 * GRAIN + 317)
                                 : shrink || !strcmp(op, "shrinkseed") ? WIDE : PREV;
    const size_t cut = !strcmp(op, "extshort") ? former + 79
                       : extend ? EXTENDED : !strcmp(op, "aligned") ? GRAIN : shrink ? GRAIN + 317 : 0;
    const size_t seed_size = extagain && !strcmp(mode, "seed") ? WIDE : former;
    const size_t boundary = ((former + GRAIN - 1) / GRAIN) * GRAIN;
    const size_t materialized = extend && boundary < cut ? boundary : cut;
    for (size_t i = 0; i < seed_size; i++) old[i] = 1 + (i*37 + i/521) % 251;
    for (size_t i = 0; i < NEXT; i++) next[i] = (i*19) % 181;
    if (!strcmp(mode, "seed")) {
        int a = getfd("target", O_WRONLY | O_CREAT | O_EXCL);
        int g = getfd("guard", O_WRONLY | O_CREAT | O_EXCL);
        for (size_t at = 0; at < seed_size;) {
            size_t n = seed_size - at < GRAIN ? seed_size - at : GRAIN;
            CK(pwrite(a, old + at, n, at) == (ssize_t)n);
            at += n;
        }
        CK(fsync(a) == 0 && close(a) == 0);
        CK(write(g, guard_bytes, sizeof guard_bytes) == sizeof guard_bytes && close(g) == 0);
        CK(link("target", "alias") == 0);
        if (extagain) CK(truncate("alias", former) == 0);
        return 0;
    }
    const int fault = !strcmp(mode, "fault"), ack = !strcmp(mode, "ack");
    const int refuse = !strcmp(mode, "refuse");
    const int refill = !strcmp(mode, "refill"), empty = !strcmp(mode, "empty");
    int a = getfd("target", ack || fault || refill || empty || refuse ? O_RDWR : O_RDONLY);
    int g = getfd("guard", O_RDONLY), alias = getfd("alias", O_RDONLY);
    ino_t guard = file(g, guard_bytes, sizeof guard_bytes, 1), ino;
    if (ack || fault || refill || empty || refuse) {
        struct stat pre, post;
        CK(fstat(a, &pre) == 0);
        ino = file(a, old, ack || fault || refuse ? former : cut, 2);
        CK(file(alias, old, ack || fault || refuse ? former : cut, 2) == ino);
        CK(lseek(a, 7111, SEEK_SET) == 7111);
        struct timespec start, finish;
        struct statx birth_pre, birth_post;
        CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &birth_pre) == 0);
        CK(birth_pre.stx_mask & STATX_BTIME);
        if (ack) {
            refused_operations(alias);
            CK(file(a, old, former, 2) == ino);
        }
        CK(clock_gettime(CLOCK_REALTIME_COARSE, &start) == 0);
        int rc = 0;
        if (refill) {
            CK(pwrite(a, next, NEXT, cut) == NEXT);
            memcpy(old + cut, next, NEXT);
        } else if (shrink || extend) {
            rc = extalign || !strcmp(op, "aligned") ? truncate("alias", cut) : ftruncate(a, cut);
        } else if (empty || !strcmp(op, "fzero")) {
            rc = ftruncate(a, 0);
        } else if (!strcmp(op, "pathzero")) {
            rc = truncate("alias", 0);
        } else {
            CK(!strcmp(op, "otrunc") || !strcmp(op, "readtrunc"));
            rc = open("alias", (!strcmp(op, "otrunc") ? O_RDWR : O_RDONLY) | O_TRUNC | O_CLOEXEC);
            if (rc >= 0) { CK(file(rc, old, 0, 2) == ino); CK(close(rc) == 0); }
        }
        if (fault) {
            CK(rc < 0 && errno == EIO);
            CK(fstat(a, &post) < 0 && errno == EIO);
            CK(pread(alias, buf, 1, 0) < 0 && errno == EIO);
            marker(mode, EIO, ino, guard);
        } else if (refuse) {
            CK((shrink || extend) && rc < 0 && errno == EOPNOTSUPP);
            CK(file(a, old, former, 2) == ino && file(alias, old, former, 2) == ino);
            CK(fstat(a, &post) == 0 && compare(pre.st_mtim, post.st_mtim) == 0 &&
               compare(pre.st_ctim, post.st_ctim) == 0 && lseek(a, 0, SEEK_CUR) == 7111);
            marker(mode, EOPNOTSUPP, ino, guard);
        } else {
            CK(rc >= 0);
            size_t expected = cut + (refill ? NEXT : 0);
            CK(file(a, old, expected, 2) == ino);
            CK(file(alias, old, expected, 2) == ino);
            CK(fstat(a, &post) == 0 && pre.st_uid == post.st_uid && pre.st_gid == post.st_gid);
            CK(post.st_blocks == (blkcnt_t)((materialized + (refill ? NEXT : 0) + 511) / 512));
            CK(statx(a, "", AT_EMPTY_PATH, STATX_BTIME, &birth_post) == 0);
            CK((birth_post.stx_mask & STATX_BTIME) &&
               birth_pre.stx_btime.tv_sec == birth_post.stx_btime.tv_sec &&
               birth_pre.stx_btime.tv_nsec == birth_post.stx_btime.tv_nsec);
            if (!refill) {
                CK(clock_gettime(CLOCK_REALTIME, &finish) == 0);
                CK(compare(pre.st_atim, post.st_atim) == 0);
                CK(compare(start, post.st_mtim) <= 0 && compare(post.st_mtim, finish) <= 0);
                CK(compare(post.st_mtim, post.st_ctim) == 0);
            }
            CK(lseek(a, 0, SEEK_CUR) == 7111 && file(g, guard_bytes, sizeof guard_bytes, 1) == guard);
            marker(mode, 0, ino, guard);
        }
        return 0; /* Init signals the host and waits without syncing or unmounting. */
    }
    CK(!strcmp(mode, "coldold") || !strcmp(mode, "coldnew") || !strcmp(mode, "coldrefill") || !strcmp(mode, "repair"));
    const int before = !strcmp(mode, "coldold"), after_refill = !strcmp(mode, "coldrefill");
    size_t size = before ? former : cut + (after_refill ? NEXT : 0);
    if (after_refill) memcpy(old + cut, next, NEXT);
    ino = file(a, old, size, 2);
    CK(file(alias, old, size, 2) == ino && ino != guard);
    if (extend) {
        struct stat st;
        CK(fstat(a, &st) == 0);
        CK(st.st_blocks == (blkcnt_t)(((before ? former : materialized) + 511) / 512));
    }
    if (strcmp(mode, "repair"))
        CK(truncate("alias", 0) < 0 && errno == EROFS);
    CK(close(a) == 0 && close(g) == 0 && close(alias) == 0);
    marker(mode, 0, ino, guard);
    return 0;
}
