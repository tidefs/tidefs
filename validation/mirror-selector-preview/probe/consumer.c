#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
enum { PAGE = 4096, PAGES = 64 * 1024 * 1024 / PAGE, N = 160 };
static unsigned char expected[PAGE] __attribute__((aligned(PAGE))), actual[PAGE] __attribute__((aligned(PAGE)));
static void fail(const char *msg) { perror(msg); exit(1); }
static void pattern(unsigned id) {
    uint32_t x = 0x4135db97 ^ (0x4ab237bdu * id);
    for (size_t i = 0; i < PAGE; ++i) { x ^= x << 13; x ^= x >> 17; x ^= x << 5; expected[i] = (unsigned char)x; }
}
static void put(int fd, unsigned page, unsigned id) {
    pattern(id);
    if (pwrite(fd, expected, PAGE, (off_t)page * PAGE) != PAGE) fail("pwrite");
}
static void check(int fd, unsigned page, unsigned id) {
    if (id) pattern(id); else memset(expected, 0, PAGE);
    if (pread(fd, actual, PAGE, (off_t)page * PAGE) != PAGE) fail("pread");
    if (memcmp(expected, actual, PAGE)) { fprintf(stderr, "wrong page %u, expected pattern %u\n", page, id); exit(2); }
}
static double now(void) { struct timespec t; if (clock_gettime(CLOCK_MONOTONIC, &t)) fail("clock"); return (double)t.tv_sec + t.tv_nsec / 1e9; }
static int cmp(const void *x, const void *y) { double a = *(const double *)x, b = *(const double *)y; return (a > b) - (a < b); }
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    int fd = open(argv[2], O_DIRECT | O_RDWR | O_CLOEXEC);
    if (fd < 0) fail("open direct");
    const char *mode = argv[1];
    if (!strcmp(mode, "seed")) {
        put(fd, PAGES - 1, 200); put(fd, 0, 201);
        if (fdatasync(fd)) fail("seed fdatasync");
    } else if (!strcmp(mode, "run")) {
        double samples[N], start = now();
        for (unsigned i = 0; i < N; ++i) {
            double begin = now();
            put(fd, (i * 13) % 32, i + 1);
            if (fdatasync(fd)) fail("run fdatasync");
            samples[i] = (now() - begin) * 1000;
        }
        double elapsed = now() - start;
        qsort(samples, N, sizeof(samples[0]), cmp);
        printf("M2:durable-overwrite %.3f ops/s %.3f ms-p95 %.6f seconds\n", N / elapsed, samples[151], elapsed);
    } else if (!strcmp(mode, "fault")) {
        put(fd, 0, 203);
        if (fdatasync(fd) != -1 || errno != EIO) { fputs("expected fdatasync EIO\n", stderr); return 1; }
        if (fdatasync(fd) != -1 || errno != EIO) { fputs("expected fenced retry EIO\n", stderr); return 1; }
        puts("M2:selector-flush-refused-and-fenced");
    } else if (!strcmp(mode, "cut")) {
        put(fd, 0, 203);
        if (fdatasync(fd)) fail("cut fdatasync");
        puts("M2:unexpected-ack");
    } else if (!strcmp(mode, "check-old") || !strcmp(mode, "check-new") || !strcmp(mode, "check")) {
        unsigned wanted[PAGES] = {0};
        wanted[0] = 201; wanted[PAGES - 1] = 200;
        if (!strcmp(mode, "check-new")) wanted[0] = 203;
        if (!strcmp(mode, "check")) for (unsigned i = 0; i < N; ++i) wanted[(i * 13) % 32] = i + 1;
        for (unsigned page = 0; page < PAGES; ++page) check(fd, page, wanted[page]);
        puts("M2:exact-64MiB");
    } else return 2;
    if (close(fd)) fail("close");
    return 0;
}
