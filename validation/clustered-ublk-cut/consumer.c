// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define BLOCK 4096
#define CAPACITY (64 * 1024 * 1024 / BLOCK)
#define FIRST 2049
static unsigned char expected[BLOCK], actual[BLOCK];
static void fail(const char *text, uint64_t block) {
    fprintf(stderr, "managed block %llu: %s (%s)\n", (unsigned long long)block,
            text, strerror(errno));
    exit(1);
}
static void transfer(int fd, void *buf, size_t size, int output, uint64_t block) {
    for (unsigned char *p = buf; size;) {
        ssize_t n = output ? send(fd, p, size, MSG_NOSIGNAL) : read(fd, p, size);
        if (n < 0 && errno == EINTR) continue;
        if (n == 0) errno = EPIPE;
        if (n <= 0) fail(output ? "send" : "short or missing reply", block);
        p += n;
        size -= (size_t)n;
    }
}
static int fault_read, require_eio;
static unsigned request(const char *path, unsigned op, uint64_t block) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    if (strlen(path) >= sizeof(addr.sun_path)) fail("socket path too long", block);
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    struct timeval deadline = {.tv_sec = 10};
    if (fd < 0 || setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &deadline, sizeof(deadline)) ||
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &deadline, sizeof(deadline)) ||
        connect(fd, (struct sockaddr *)&addr, sizeof(addr))) fail("connect", block);
    unsigned char header[9] = {(unsigned char)op};
    for (unsigned i = 0; i < 8; ++i) header[1+i] = (unsigned char)(block >> (i*8));
    transfer(fd, header, sizeof(header), 1, block);
    if (op == 2) transfer(fd, expected, BLOCK, 1, block);
    unsigned char status[4];
    if (fault_read) {
        // A fault can close the managed consumer before it can reply. Only
        // EOF before any status/payload or an exact EIO status counts.
        ssize_t n;
        do { n = read(fd, status, sizeof(status)); } while (n < 0 && errno == EINTR);
        if (n == 0 && !require_eio) { close(fd); return EIO; }
        if (n == 0) errno = EPIPE;
        if (n <= 0) fail("fault did not return EIO", block);
        transfer(fd, status + n, sizeof(status) - (size_t)n, 0, block);
    } else {
        transfer(fd, status, sizeof(status), 0, block);
    }
    unsigned code = 0;
    for (unsigned i = 0; i < 4; ++i) code |= (unsigned)status[i] << (8*i);
    if (!code && op == 1 && !fault_read) transfer(fd, actual, BLOCK, 0, block);
    if (fault_read && code == EIO) {
        unsigned char byte;
        ssize_t n;
        do { n = read(fd, &byte, 1); } while (n < 0 && errno == EINTR);
        if (n != 0) fail("fault reply did not end without payload", block);
    }
    if (close(fd)) fail("close", block);
    return code;
}
static void pattern(uint64_t block) {
    uint64_t s = block ^ UINT64_C(0xefba9eb2872acd30);
    for (unsigned i = 0; i < BLOCK; ++i) {
        s ^= s << 13; s ^= s >> 7; s ^= s << 17;
        expected[i] = (unsigned char)s;
    }
}
static uint64_t monotonic_ns(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now)) fail("clock", 0);
    return (uint64_t)now.tv_sec * UINT64_C(1000000000) + (uint64_t)now.tv_nsec;
}
static void cpu_times(unsigned long long ticks[8]) {
    FILE *f = fopen("/proc/stat", "r");
    if (!f || fscanf(f, "cpu %llu %llu %llu %llu %llu %llu %llu %llu",
                     &ticks[0], &ticks[1], &ticks[2], &ticks[3], &ticks[4],
                     &ticks[5], &ticks[6], &ticks[7]) != 8) fail("cpu times", 0);
    fclose(f);
}
static int by_time(const void *a, const void *b) {
    uint64_t l = *(const uint64_t *)a, r = *(const uint64_t *)b;
    return (l > r) - (l < r);
}
static uint64_t direct_read(int fd, uint64_t block) {
    _Alignas(BLOCK) unsigned char page[BLOCK];
    pattern(block);
    uint64_t start = monotonic_ns();
    if (pread(fd, page, sizeof(page), (off_t)(block * BLOCK)) != BLOCK)
        fail("direct read", block);
    uint64_t elapsed = monotonic_ns() - start;
    if (memcmp(page, expected, BLOCK)) { errno = EILSEQ; fail("direct bytes differ", block); }
    return elapsed;
}
/* Measure one block. The preceding untimed read either warms its two frames
 * or displaces them; verify the bytes for both reads. */
static int time_read(const char *disk, uint64_t block, int hot) {
    enum { SAMPLES = 32 };
    uint64_t ns[SAMPLES];
    unsigned long long before[8], after[8], ticks = 0;
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux disk", block);
    cpu_times(before);
    for (size_t i = 0; i < SAMPLES; ++i) {
        direct_read(fd, hot ? block : FIRST);
        ns[i] = direct_read(fd, block);
    }
    cpu_times(after);
    if (close(fd)) fail("close direct Linux disk", block);
    for (size_t i = 0; i < 8; ++i) ticks += after[i] - before[i];
    qsort(ns, SAMPLES, sizeof(ns[0]), by_time);
    printf("CUT-TIMING %s %d %.3f %.3f %.3f\n", hot ? "hot" : "miss", SAMPLES,
           (ns[SAMPLES/2-1] + ns[SAMPLES/2]) / 2e6, ns[(SAMPLES*95+99)/100-1] / 1e6,
           ticks ? 100.0 * (after[7] - before[7]) / ticks : 0.0);
    return 0;
}
/* Check the Linux DATA completion itself, not a later flush or socket EOF. */
static int refuse_direct_write(const char *disk, uint64_t block) {
    _Alignas(BLOCK) unsigned char page[BLOCK];
    pattern(block);
    memcpy(page, expected, BLOCK);
    int fd = open(disk, O_WRONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux disk", block);
    ssize_t n = pwrite(fd, page, sizeof(page), (off_t)(block * BLOCK));
    if (n >= 0) {
        errno = EPROTO;
        fail("minority write completed", block);
    }
    if (errno != EIO) fail("expected Linux EIO", block);
    if (close(fd)) fail("close direct Linux disk", block);
    return 0;
}
static void check(const char *path, uint64_t block, int write) {
    pattern(block);
    unsigned code = request(path, write ? 2 : 1, block);
    if (code) { errno = (int)code; fail("request refused", block); }
    if (!write && memcmp(actual, expected, BLOCK)) { errno = EILSEQ; fail("readback differs", block); }
}
static void flush(const char *path) {
    unsigned code = request(path, 3, 0);
    if (code) { errno = (int)code; fail("flush refused", 0); }
}
int main(int argc, char **argv) {
    /* FD 4 belongs to init, so its slot stays held after this helper exits. */
    if (argc == 2 && !strcmp(argv[1], "hold-cache-slot"))
        return flock(4, LOCK_EX | LOCK_NB) ? 1 : 0;
    if (argc != 4) return 2;
    require_eio = !strcmp(argv[1], "refuse-eio");
    fault_read = require_eio || !strcmp(argv[1], "refuse");
    int read_one = !strcmp(argv[1], "read-one");
    int write_one = !strcmp(argv[1], "write-one");
    int sweep = !strcmp(argv[1], "read-sweep");
    int hot = !strcmp(argv[1], "time-hot"), miss = !strcmp(argv[1], "time-miss");
    int minority_write = !strcmp(argv[1], "minority-write");
    if (!fault_read && !read_one && !write_one && !sweep && !minority_write && !hot && !miss &&
        strcmp(argv[1], "write") && strcmp(argv[1], "read")) return 2;
    int write = !strcmp(argv[1], "write");
    const char *path = argv[2];
    char *end;
    unsigned long count = strtoul(argv[3], &end, 10);
    if (!count || count > 1024 || *end) return 2;
    if (hot || miss) return count > 1 ? time_read(path, FIRST + count - 1, hot) : 2;
    if (minority_write) return refuse_direct_write(path, FIRST + count);
    if (fault_read) {
        if (request(path, 1, FIRST + count - 1) != EIO) return 1;
        printf("CUT-COLD-REFUSED\nCUT-REFUSED-BLOCK %lu\n", count);
        return 0;
    }
    if (read_one || write_one) {
        check(path, FIRST + count - 1, write_one);
        if (write_one) flush(path);
        printf("CUT-EXACT %s %lu\n", argv[1], count);
        return 0;
    }
    struct timespec start, done;
    if (clock_gettime(CLOCK_MONOTONIC, &start)) return 2;
    for (unsigned long i = 0; i < count; ++i) {
        check(path, FIRST+i, write);
        if ((i+1) % 128 == 0) { printf("CUT-PROGRESS %s %lu\n", argv[1], i+1); fflush(stdout); }
    }
    if (write) {
        flush(path);
    } else if (!sweep) {
        memset(expected, 0, BLOCK);
        if (request(path, 1, CAPACITY-1) || memcmp(actual, expected, BLOCK)) fail("last block is not a hole", CAPACITY-1);
        if (request(path, 1, CAPACITY) != EINVAL) fail("past end did not return EINVAL", CAPACITY);
    }
    if (clock_gettime(CLOCK_MONOTONIC, &done)) return 2;
    printf("CUT-EXACT %s %lu %.3f\n", argv[1], count,
           (double)(done.tv_sec-start.tv_sec) + (done.tv_nsec-start.tv_nsec)/1e9);
    return 0;
}
