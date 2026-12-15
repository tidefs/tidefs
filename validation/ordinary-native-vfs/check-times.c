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
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "line %d %s: %s\n", __LINE__, #x, strerror(errno)); exit(1); } } while (0)

static const struct timespec wanted[2] = {{-2208988800LL, 123456789}, {1700000000, 987654321}};
static const struct timespec omitted[2] = {{0, UTIME_OMIT}, {0, UTIME_OMIT}};
static const char file[] = "target";
static const char bytes[] = "same dataset target\n";

static int cmp(struct timespec a, struct timespec b)
{
    if (a.tv_sec != b.tv_sec) return a.tv_sec < b.tv_sec ? -1 : 1;
    return (a.tv_nsec > b.tv_nsec) - (a.tv_nsec < b.tv_nsec);
}

static void emit(const char *label, int fd)
{
    struct stat s;
    struct statx sx;
    char buffer[sizeof(bytes)];
    CHECK(fstat(fd, &s) == 0 && S_ISREG(s.st_mode) && s.st_size == sizeof(bytes)-1);
    CHECK(statx(fd, "", AT_EMPTY_PATH, STATX_BASIC_STATS | STATX_BTIME, &sx) == 0);
    CHECK(pread(fd, buffer, sizeof(buffer), 0) == sizeof(bytes)-1);
    CHECK(!memcmp(buffer, bytes, sizeof(bytes)-1));
    printf("M3:times-%s=%ju:%o:%ju:%jd.%09ld:%jd.%09ld:%jd.%09ld:%jd.%09u\n",
           label, (uintmax_t)s.st_ino, s.st_mode, (uintmax_t)s.st_nlink,
           (intmax_t)s.st_atim.tv_sec, s.st_atim.tv_nsec, (intmax_t)s.st_mtim.tv_sec,
           s.st_mtim.tv_nsec, (intmax_t)s.st_ctim.tv_sec, s.st_ctim.tv_nsec,
           (intmax_t)sx.stx_btime.tv_sec, sx.stx_btime.tv_nsec);
}

int main(int argc, char **argv)
{
    CHECK(argc == 2 && chdir("/child") == 0);
    const char *phase = argv[1];
    int fd = open(file, O_RDONLY | O_CLOEXEC);
    CHECK(fd >= 0);
    struct stat before, after;
    CHECK(fstat(fd, &before) == 0);
    if (!strcmp(phase, "timefault")) {
        CHECK(futimens(fd, wanted) == -1 && errno == EIO);
        CHECK(fstat(fd, &after) == -1 && errno == EIO);
    } else if (!strcmp(phase, "timenow")) {
        struct timespec start, end;
        struct timespec mixed[2] = {{0, UTIME_NOW}, {0, UTIME_OMIT}};
        /* Linux current_time() can use the coarse realtime clock. */
        CHECK(clock_gettime(CLOCK_REALTIME_COARSE, &start) == 0);
        CHECK(utimensat(AT_FDCWD, file, mixed, 0) == 0);
        CHECK(clock_gettime(CLOCK_REALTIME, &end) == 0 && fstat(fd, &after) == 0);
        CHECK(cmp(start, after.st_atim) <= 0 && cmp(after.st_atim, end) <= 0);
        CHECK(cmp(before.st_mtim, after.st_mtim) == 0);
        struct stat preserved = after;
        CHECK(futimens(fd, omitted) == 0 && fstat(fd, &after) == 0);
        CHECK(cmp(preserved.st_atim, after.st_atim) == 0 && cmp(preserved.st_mtim, after.st_mtim) == 0);
        CHECK(cmp(preserved.st_ctim, after.st_ctim) == 0);
        CHECK(futimens(fd, NULL) == 0 && fstat(fd, &after) == 0);
        CHECK(cmp(after.st_atim, after.st_mtim) == 0 && cmp(after.st_atim, after.st_ctim) == 0);
        CHECK(cmp(start, after.st_atim) <= 0);
        pid_t uid_test = fork();
        CHECK(uid_test >= 0);
        if (uid_test == 0) {
            CHECK(setgid(65534) == 0 && setuid(65534) == 0);
            CHECK(futimens(fd, wanted) == -1 && errno == EPERM);
            CHECK(futimens(fd, NULL) == -1 && errno == EACCES);
            _exit(0);
        }
        int status;
        CHECK(waitpid(uid_test, &status, 0) == uid_test && WIFEXITED(status) && WEXITSTATUS(status) == 0);
        CHECK(fstat(fd, &before) == 0 && cmp(before.st_ctim, after.st_ctim) == 0);
        struct timespec overflow[2] = {{9700000000LL, 0}, {0, UTIME_OMIT}};
        CHECK(futimens(fd, overflow) == -1 && errno == EOVERFLOW);
        CHECK(fstat(fd, &before) == 0 && cmp(before.st_ctim, after.st_ctim) == 0);
        emit(phase, fd);
    } else {
        if (!strcmp(phase, "timewrite")) {
            CHECK(futimens(fd, wanted) == 0 && fstat(fd, &after) == 0);
            CHECK(cmp(before.st_ctim, after.st_ctim) <= 0);
        }
        if (strcmp(phase, "timeold")) {
            CHECK(fstat(fd, &after) == 0);
            CHECK(cmp(after.st_atim, wanted[0]) == 0 && cmp(after.st_mtim, wanted[1]) == 0);
        }
        emit(phase, fd);
    }
    CHECK(close(fd) == 0);
    return 0;
}
