// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#define BLOCK 4096
#define CAPACITY (64 * 1024 * 1024 / BLOCK)
#define FIRST 2049
#define PEER_CELLS 320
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
static int fault_read, require_eio, long_fragments;
static unsigned request(const char *path, unsigned op, uint64_t block) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX};
    if (strlen(path) >= sizeof(addr.sun_path)) fail("socket path too long", block);
    strcpy(addr.sun_path, path);
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    /* A write can spend up to 22 seconds reconciling its exact operand.
     * The fixture must not abandon the Linux I/O before that budget ends. */
    struct timeval deadline = {.tv_sec = op == 2 ? 30 : 10};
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
    if (long_fragments && block >= FIRST && block < FIRST + 32)
        memset(expected + BLOCK - 64, 0, 64);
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
static void direct_block(int fd, uint64_t block, int write, const unsigned char *want) {
    _Alignas(BLOCK) unsigned char page[BLOCK];
    off_t at = (off_t)(block * BLOCK);
    if (write) memcpy(page, want, BLOCK);
    ssize_t n = write ? pwrite(fd, page, sizeof(page), at) : pread(fd, page, sizeof(page), at);
    if (n != BLOCK) {
        if (n >= 0) errno = EIO;
        fail(write ? "direct write" : "direct read", block);
    }
    if (!write && memcmp(page, want, BLOCK)) {
        errno = EILSEQ;
        fail("direct readback differs", block);
    }
}
static void verify_zeroout(int fd, int zeroed) {
    const unsigned char zero[BLOCK] = {0};
    for (uint64_t block = FIRST; block < FIRST + 3; block++) {
        pattern(block);
        direct_block(fd, block, 0, zeroed && block == FIRST + 1 ? zero : expected);
    }
}

static int zeroout(const char *disk, int cold) {
    const uint64_t target = FIRST + 1;
    int fd = open(disk, (cold ? O_RDONLY : O_RDWR) | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux disk", target);
    if (!cold) {
        for (uint64_t block = FIRST; block < FIRST + 3; block++) {
            pattern(block);
            direct_block(fd, block, 1, expected);
        }
        if (fdatasync(fd)) fail("sync initial Linux blocks", target);
        verify_zeroout(fd, 0);
        uint64_t range[] = {target * BLOCK, BLOCK};
        if (ioctl(fd, BLKDISCARD, range) == 0) {
            errno = EPROTO;
            fail("unsupported discard completed", target);
        }
        if (errno != EOPNOTSUPP) fail("discard did not return EOPNOTSUPP", target);
        verify_zeroout(fd, 0);
        puts("CUT-LINUX-DISCARD-REFUSED-UNCHANGED");
        if (ioctl(fd, BLKZEROOUT, range)) fail("zero one Linux block", target);
    }
    verify_zeroout(fd, 1);
    if (close(fd)) fail("close direct Linux disk", target);
    puts(cold ? "CUT-LINUX-ZEROOUT-COLD-EXACT" : "CUT-LINUX-ZEROOUT-ACKED-EXACT");
    return 0;
}

static uint64_t monotonic_ns(void) {
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) fail("clock_gettime", FIRST);
    return (uint64_t)ts.tv_sec * 1000000000 + (uint64_t)ts.tv_nsec;
}
/* FIRST follows a hole at the aligned start of this 128 KiB window. */
enum { WINDOW_BLOCKS = 32, WINDOW_BYTES = WINDOW_BLOCKS * BLOCK, WINDOW_SAMPLES = 64 };
static void expected_window(unsigned char *want, unsigned long populated) {
    memset(want, 0, WINDOW_BYTES);
    for (unsigned long i = 0; i < populated; i++) {
        pattern(FIRST + i);
        memcpy(want + (i + 1) * BLOCK, expected, BLOCK);
    }
}
static uint64_t window_sample(int fd, unsigned char *page, const unsigned char *want,
                              size_t total, size_t step) {
    const uint64_t first = FIRST - 1;
    const off_t offset = first * BLOCK;
    memset(page, 0x55, total);
    const uint64_t start = monotonic_ns();
    for (size_t i = 0; i < total; i += step) {
        if (pread(fd, page + i, step, offset + i) != (ssize_t)step)
            fail("read window", first + i / BLOCK);
    }
    const uint64_t elapsed = monotonic_ns() - start;
    if (memcmp(page, want, total)) { errno = EILSEQ; fail("window contents", first); }
    return elapsed;
}
static int read_window(const char *disk, unsigned long populated, int wide, size_t total,
                       unsigned samples) {
    _Alignas(BLOCK) unsigned char page[WINDOW_BYTES];
    unsigned char want[WINDOW_BYTES];
    uint64_t ns[WINDOW_SAMPLES];
    if (populated >= WINDOW_BLOCKS || (FIRST - 1) % WINDOW_BLOCKS ||
        samples == 0 || samples > WINDOW_SAMPLES) return 2;
    expected_window(want, populated);
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open read window", FIRST);
    const size_t step = wide ? total : BLOCK;
    const uint64_t start = monotonic_ns();
    for (unsigned i = 0; i < samples; i++) ns[i] = window_sample(fd, page, want, total, step);
    const uint64_t elapsed = monotonic_ns() - start;
    if (close(fd)) fail("close read window", FIRST);
    if (samples == 1) {
        printf("CUT-WINDOW-NS %s %llu\n", wide ? "wide" : "split", (unsigned long long)ns[0]);
    } else {
        printf("CUT-WIDE-BATCH %u %llu", samples, (unsigned long long)elapsed);
        for (unsigned i = 0; i < samples; i++) printf(" %llu", (unsigned long long)ns[i]);
        putchar('\n');
    }
    return fflush(stdout) == EOF;
}
/* Both readers use the same guest clock. A missed release is not queued. */
enum { NS_PER_MS = 1000000, LOAD_SLACK_MS = 5, LOAD_MIN_MS = 10,
       LOAD_MAX_MS = 50, LOAD_SLOTS = 45000 / LOAD_MIN_MS };
struct load_event { uint64_t issue, done; };
struct paced_load {
    atomic_bool stop;
    int fd;
    uint64_t epoch, period;
    const unsigned char *want;
    struct load_event events[LOAD_SLOTS];
};
static void sleep_until(uint64_t ns) {
    struct timespec ts = { .tv_sec = ns / 1000000000, .tv_nsec = ns % 1000000000 };
    int rc;
    do { rc = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &ts, NULL); } while (rc == EINTR);
    if (rc) { errno = rc; fail("sleep until load release", FIRST); }
}
/* A sleeping witness, not a CPU burner. Keep samples in memory until
 * the window is over. One runnable thread cannot speak for every vCPU. */
enum { WAKE_MS = 10, WAKE_SLOTS = 45000 / WAKE_MS };
struct wake_probe {
    atomic_bool stop;
    uint64_t epoch;
    uint64_t late[WAKE_SLOTS];
};
static void *observe_wake(void *arg) {
    struct wake_probe *w = arg;
    const uint64_t period = WAKE_MS * NS_PER_MS;
    for (unsigned i = 0; i < WAKE_SLOTS; ++i) {
        uint64_t due = w->epoch + i * period;
        sleep_until(due);
        if (atomic_load_explicit(&w->stop, memory_order_relaxed)) return NULL;
        uint64_t lag = monotonic_ns() - due;
        w->late[i] = lag + 1; // Zero means no observation at this slot.
        i += lag / period;
    }
    errno = ETIMEDOUT;
    fail("wake probe exhausted its slot budget", FIRST);
    return NULL;
}
static void finish_wake(struct wake_probe *w, pthread_t thread, uint64_t begin, uint64_t end) {
    atomic_store_explicit(&w->stop, 1, memory_order_relaxed);
    int rc = pthread_join(thread, NULL);
    if (rc) { errno = rc; fail("join wake probe", FIRST); }
    const uint64_t period = WAKE_MS * NS_PER_MS;
    unsigned due = 0, seen = 0, late10 = 0, late50 = 0;
    uint64_t max = 0;
    for (unsigned i = 0; i < WAKE_SLOTS; ++i) {
        uint64_t release = w->epoch + i * period;
        if (release < begin) continue;
        if (release >= end) break;
        ++due;
        if (!w->late[i]) continue;
        ++seen;
        uint64_t lag = w->late[i] - 1;
        late10 += lag >= 10 * NS_PER_MS;
        late50 += lag >= 50 * NS_PER_MS;
        if (lag > max) max = lag;
    }
    printf("CUT-SIBLING-WAKE %u %u %u %u %llu\n", due, seen, late10, late50,
           (unsigned long long)max);
}
static void *pace_load(void *arg) {
    struct paced_load *load = arg;
    _Alignas(BLOCK) unsigned char page[8 * BLOCK];
    const off_t offset = (FIRST - 1) * BLOCK;
    for (unsigned slot = 0; slot < LOAD_SLOTS; ++slot) {
        uint64_t release = load->epoch + slot * load->period;
        sleep_until(release);
        if (atomic_load_explicit(&load->stop, memory_order_relaxed)) return NULL;
        memset(page, 0x55, sizeof(page));
        uint64_t issued = monotonic_ns();
        if (issued - release >= LOAD_SLACK_MS * NS_PER_MS) {
            // Skip every release we already missed, rather than catch up.
            slot = (issued - load->epoch) / load->period;
            continue;
        }
        if (pread(load->fd, page, sizeof(page), offset) != sizeof(page))
            fail("paced sibling load read", FIRST);
        load->events[slot] = (struct load_event){ issued, monotonic_ns() };
        if (memcmp(page, load->want, sizeof(page))) { errno = EILSEQ; fail("paced load bytes", FIRST); }
    }
    errno = ETIMEDOUT;
    fail("paced load exhausted its slot budget", FIRST);
    return NULL;
}
static int paced_window(const char *load_disk, const char *probe_disk, const char *arg, int diagnostic) {
    char *end;
    unsigned long ms = strtoul(arg, &end, 10);
    if (*end || (ms && (ms < LOAD_MIN_MS || ms > LOAD_MAX_MS)) || (!ms && !diagnostic)) return 2;
    _Alignas(BLOCK) unsigned char page[WINDOW_BYTES];
    unsigned char want[WINDOW_BYTES];
    uint64_t ns[WINDOW_SAMPLES];
    expected_window(want, 2);
    int load_fd = ms ? open(load_disk, O_RDONLY | O_DIRECT | O_CLOEXEC) : -1;
    int probe_fd = open(probe_disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if ((ms && load_fd < 0) || probe_fd < 0) fail("open paced sibling devices", FIRST);
    const uint64_t epoch = monotonic_ns() + 50 * NS_PER_MS;
    struct paced_load load = { .fd = load_fd, .epoch = epoch, .period = ms * NS_PER_MS, .want = want };
    pthread_t thread, wake_thread;
    struct wake_probe wake = { .epoch = epoch };
    int rc;
    if (diagnostic) {
        rc = pthread_create(&wake_thread, NULL, observe_wake, &wake);
        if (rc) { errno = rc; fail("start wake probe", FIRST); }
    }
    if (ms) {
        rc = pthread_create(&thread, NULL, pace_load, &load);
        if (rc) { errno = rc; fail("start paced load", FIRST); }
    }
    sleep_until(epoch + 100 * NS_PER_MS);
    if (diagnostic && (puts("CUT-SIBLING-PROBE-BEGIN") == EOF || fflush(stdout)))
        fail("announce start of sibling probe", FIRST);
    uint64_t begin = monotonic_ns();
    for (unsigned i = 0; i < WINDOW_SAMPLES; ++i)
        ns[i] = window_sample(probe_fd, page, want, WINDOW_BYTES, WINDOW_BYTES);
    uint64_t end_ns = monotonic_ns();
    atomic_store_explicit(&load.stop, 1, memory_order_relaxed);
    if (diagnostic && (puts("CUT-SIBLING-PROBE-END") == EOF || fflush(stdout)))
        fail("announce end of sibling probe", FIRST);
    if (diagnostic) finish_wake(&wake, wake_thread, begin, end_ns);
    if (ms) {
        rc = pthread_join(thread, NULL);
        if (rc) { errno = rc; fail("wait for paced load", FIRST); }
    }
    if (close(probe_fd) || (ms && close(load_fd))) fail("close paced sibling devices", FIRST);
    unsigned offered = 0, issued = 0, completed = 0, carry = 0;
    uint64_t max_delay = 0;
    for (unsigned slot = 0; ms && slot < LOAD_SLOTS; ++slot) {
        const uint64_t release = epoch + slot * load.period;
        const struct load_event ev = load.events[slot];
        if (release >= end_ns) break;
        if (release < begin) {
            carry += ev.issue && ev.done > begin;
            continue;
        }
        ++offered;
        if (!ev.issue || ev.issue >= end_ns) continue;
        ++issued;
        completed += ev.done <= end_ns;
        if (ev.issue - release > max_delay) max_delay = ev.issue - release;
    }
    if (ms) printf("CUT-SIBLING-PACE %lu %u %u %u %u %llu\n", ms, offered, issued, completed, carry,
           (unsigned long long)max_delay);
    printf("CUT-WIDE-BATCH %u %llu", WINDOW_SAMPLES, (unsigned long long)(end_ns - begin));
    for (unsigned i = 0; i < WINDOW_SAMPLES; ++i) printf(" %llu", (unsigned long long)ns[i]);
    putchar('\n');
    return fflush(stdout) == EOF;
}
/* Keep one QD1 reader active until the sibling batch ends or recall refuses
 * a new 32 KiB request. The first successful I/O arms the host fixture. */
static int sibling_load(const char *disk, const char *stop_path, int recall) {
    enum { BYTES = 8 * BLOCK };
    _Alignas(BLOCK) unsigned char page[BYTES];
    unsigned char want[WINDOW_BYTES];
    expected_window(want, 2);
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open sibling load", FIRST);
    const uint64_t deadline = monotonic_ns() + 45000000000ULL;
    unsigned exact = 0;
    int refused = 0;
    for (;;) {
        if (!recall && access(stop_path, F_OK) == 0) break;
        if (monotonic_ns() >= deadline) { errno = ETIMEDOUT; fail("sibling load deadline", FIRST); }
        memset(page, 0x55, sizeof(page));
        ssize_t got = pread(fd, page, sizeof(page), (off_t)(FIRST - 1) * BLOCK);
        if (got == sizeof(page)) {
            if (memcmp(page, want, sizeof(page))) { errno = EILSEQ; fail("sibling load bytes", FIRST); }
            if (++exact == 1) {
                puts("CUT-SIBLING-LOAD-ACTIVE");
                if (fflush(stdout)) fail("announce active sibling load", FIRST);
            }
        } else if (recall && got == -1 && errno == EIO) {
            for (size_t i = 0; i < sizeof(page); ++i) {
                if (page[i] != 0x55) { errno = EILSEQ; fail("recall published a prefix", FIRST); }
            }
            refused = 1;
            break;
        } else {
            fail("sibling load unexpected read result", FIRST);
        }
    }
    if (close(fd)) fail("close sibling load", FIRST);
    if (!exact || (recall && !refused)) { errno = EIO; fail("missing exact read or recall refusal", FIRST); }
    printf("CUT-SIBLING-LOAD-DONE %u %d\n", exact, refused);
    return fflush(stdout) == EOF;
}
/* Separate Linux reads during re-election, never a retry of an RPC. */
static int range_recover(const char *disk) {
    enum { BYTES = 8 * BLOCK };
    _Alignas(BLOCK) unsigned char page[BYTES];
    unsigned char want[WINDOW_BYTES];
    expected_window(want, 2);
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open recovering reader", FIRST);
    const uint64_t deadline = monotonic_ns() + 15000000000ULL;
    for (unsigned refused = 0;; ++refused) {
        memset(page, 0x55, sizeof(page));
        ssize_t got = pread(fd, page, sizeof(page), (off_t)(FIRST - 1) * BLOCK);
        if (got == sizeof(page)) {
            if (memcmp(page, want, sizeof(page))) { errno = EILSEQ; fail("recovered range contents", FIRST); }
            printf("CUT-STREAM-RECOVERY-READS %u\n", refused);
            break;
        }
        if (got != -1 || errno != EIO) fail("unexpected recovery read result", FIRST);
        for (size_t i = 0; i < sizeof(page); ++i) {
            if (page[i] != 0x55) { errno = EILSEQ; fail("recovery read published a prefix", FIRST); }
        }
        if (monotonic_ns() >= deadline) fail("no exact recovered range after 15 seconds", FIRST);
        usleep(100000);
    }
    if (close(fd)) fail("close recovering reader", FIRST);
    return 0;
}
static int time_direct_reads(const char *disk, unsigned long blocks, unsigned samples) {
    uint64_t block = FIRST + blocks - 1;
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open timed direct reader", block);
    pattern(block);
    uint64_t ns[16];
    for (unsigned i = 0; i < samples; i++) {
        uint64_t start = monotonic_ns();
        direct_block(fd, block, 0, expected);
        ns[i] = monotonic_ns() - start;
    }
    if (close(fd)) fail("close timed direct reader", block);
    printf("CUT-RAM-SAMPLES");
    for (unsigned i = 0; i < samples; i++) printf(" %llu", (unsigned long long)ns[i]);
    putchar('\n');
    return fflush(stdout) == EOF;
}
static void refuse_direct_read(int fd, uint64_t block) {
    _Alignas(BLOCK) unsigned char page[BLOCK];
    memset(page, 0x55, sizeof(page));
    ssize_t n = pread(fd, page, sizeof(page), (off_t)(block * BLOCK));
    if (n != -1 || errno != EIO) fail("expected direct Linux EIO", block);
    for (unsigned i = 0; i < BLOCK; ++i) {
        if (page[i] != 0x55) { errno = EILSEQ; fail("refused read changed the destination", block); }
    }
}
static int successor_read_probe(const char *disk, unsigned long count) {
    uint64_t target = FIRST + (count > 1 ? count - 2 : 0);
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct successor", target);
    for (uint64_t block = FIRST; block < target && block < FIRST + 3; ++block) {
        pattern(block);
        direct_block(fd, block, 0, expected);
    }
    printf("CUT-SUCCESSOR-READ-ARM %llu\n", (unsigned long long)target);
    if (fflush(stdout)) fail("publish successor read marker", target);
    char command[32];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-AFTER-PROBE-CUT\n"))
        return 2;
    pattern(target);
    direct_block(fd, target, 0, expected);
    if (close(fd)) fail("close direct successor", target);
    printf("CUT-SUCCESSOR-READ-RECOVERED %llu\n", (unsigned long long)target);
    return 0;
}
static int cold_fault_read(const char *disk, int warm_guard) {
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux reader", FIRST);
    const unsigned char hole[BLOCK] = {0};
    if (warm_guard) {
        pattern(FIRST);
        direct_block(fd, FIRST, 0, expected);
    }
    direct_block(fd, CAPACITY - 1, 0, hole);
    puts("CUT-FAULT-ARM");
    if (fflush(stdout)) fail("publish cold read marker", FIRST);
    char command[16];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-COLD\n"))
        return 2;
    refuse_direct_read(fd, FIRST + warm_guard);
    if (close(fd)) fail("close direct Linux reader", FIRST);
    puts("CUT-COLD-REFUSED");
    return 0;
}
static int source_connect_refused(const char *disk) {
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux reader", FIRST);
    const unsigned char hole[BLOCK] = {0};
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    puts("CUT-CONNECT-ARM");
    if (fflush(stdout)) fail("publish connect cut marker", FIRST);
    char command[24];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "REFUSE-CONNECT\n"))
        return 2;
    refuse_direct_read(fd, FIRST + 1);
    refuse_direct_read(fd, FIRST + 1);
    direct_block(fd, FIRST, 0, expected);
    puts("CUT-CONNECT-REFUSED");
    if (fflush(stdout)) fail("publish connect refusal marker", FIRST);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "RESTORE-CONNECT\n"))
        return 2;
    pattern(FIRST + 1);
    direct_block(fd, FIRST + 1, 0, expected);
    direct_block(fd, CAPACITY - 1, 0, hole);
    if (close(fd)) fail("close direct Linux reader", FIRST);
    puts("CUT-CONNECT-EXACT");
    return 0;
}
static void mixed_pattern(int zero_head) {
    pattern(FIRST + 2);
    // The canonical first frame carries 4032 bytes of the Linux block.
    if (zero_head) memset(expected, 0, BLOCK - 64);
    else memset(expected + BLOCK - 64, 0, 64);
}
static int write_mixed(const char *disk, int zero_head) {
    uint64_t block = FIRST + 2;
    int fd = open(disk, O_RDWR | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open mixed-block writer", block);
    mixed_pattern(zero_head);
    direct_block(fd, block, 1, expected);
    if (fdatasync(fd)) fail("sync mixed-block write", block);
    direct_block(fd, block, 0, expected);
    if (close(fd)) fail("close mixed-block writer", block);
    return 0;
}
static int source_returned(const char *disk, const char *zero, const char *mixed, int pair_refill) {
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux reader", FIRST);
    const unsigned char hole[BLOCK] = {0};
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    direct_block(fd, CAPACITY - 1, 0, hole);
    char command[24];
    if (zero) {
        puts("CUT-ZERO-ARM");
        if (fflush(stdout) || !fgets(command, sizeof(command), stdin) ||
            strcmp(command, "READ-ZERO\n")) return 2;
        uint64_t ns[8];
        for (unsigned i = 0; i < 8; ++i) {
            uint64_t start = monotonic_ns();
            direct_block(fd, CAPACITY - 2 - i, 0, hole);
            ns[i] = monotonic_ns() - start;
        }
        fputs("CUT-ZERO-NS", stdout);
        for (unsigned i = 0; i < 8; ++i) printf(" %llu", (unsigned long long)ns[i]);
        puts("");
    }
    if (mixed) {
        puts("CUT-MIXED-BLOCK-ARM");
        if (fflush(stdout) || !fgets(command, sizeof(command), stdin) ||
            strcmp(command, "READ-MIXED-BLOCK\n")) return 2;
        mixed_pattern(!strcmp(mixed, "head"));
        direct_block(fd, FIRST + 2, 0, expected);
        puts("CUT-MIXED-BLOCK-EXACT");
    }
    if (pair_refill) {
        for (unsigned i = 1; i <= 2; ++i) {
            if (fflush(stdout) || !fgets(command, sizeof(command), stdin) ||
                strcmp(command, "READ-PAIR\n")) return 2;
            pattern(FIRST);
            direct_block(fd, FIRST, 0, expected);
            printf("CUT-PAIR-EXACT %u\n", i);
        }
    }
    puts("CUT-SOURCE-RETURN-ARM");
    if (fflush(stdout)) fail("publish source return marker", FIRST);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-AFTER-RETURN\n"))
        return 2;
    refuse_direct_read(fd, FIRST + 1);
    refuse_direct_read(fd, FIRST + 1);
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    direct_block(fd, CAPACITY - 1, 0, hole);
    if (zero) {
        if (!strcmp(zero, "local")) direct_block(fd, CAPACITY - 32, 0, hole);
        else refuse_direct_read(fd, CAPACITY - 32);
    }
    if (pair_refill) {
        refuse_direct_read(fd, FIRST + 2);
    } else if (mixed) {
        mixed_pattern(!strcmp(mixed, "head"));
        direct_block(fd, FIRST + 2, 0, expected);
    }
    if (close(fd)) fail("close direct Linux reader", FIRST);
    puts("CUT-SOURCE-RETURN-EXACT");
    return 0;
}
static int reader_leader_cut(const char *disk, unsigned long count) {
    const uint64_t cold = FIRST + count - 1;
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux reader", FIRST);
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    puts("CUT-LEADER-ARM");
    if (fflush(stdout)) fail("publish reader marker", FIRST);
    char command[32];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-COLD\n"))
        return 2;
    pattern(cold);
    direct_block(fd, cold, 0, expected);
    puts("CUT-LEADER-COLD-EXACT");
    if (fflush(stdout)) fail("publish cold read marker", cold);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-WARM\n"))
        return 2;
    direct_block(fd, cold, 0, expected);
    puts("CUT-LEADER-WARM-EXACT");
    if (fflush(stdout)) fail("publish warm read marker", cold);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-HOLE\n"))
        return 2;
    const unsigned char hole[BLOCK] = {0};
    direct_block(fd, CAPACITY - 1, 0, hole);
    if (close(fd)) fail("close direct Linux reader", cold);
    puts("CUT-LEADER-HOLE-EXACT");
    return 0;
}
static int minority_reader(const char *disk, unsigned long count, int mixed_head) {
    int fd = open(disk, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux reader", FIRST);
    const unsigned char hole[BLOCK] = {0};
    const unsigned long cold = FIRST + count - 1;
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    direct_block(fd, CAPACITY - 1, 0, hole);
    if (mixed_head) {
        mixed_pattern(1);
        direct_block(fd, FIRST + 2, 0, expected);
    }
    puts("CUT-MINORITY-ARM");
    if (fflush(stdout)) fail("publish minority marker", FIRST);
    char command[24];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-IN-MINORITY\n"))
        return 2;
    refuse_direct_read(fd, cold);
    refuse_direct_read(fd, FIRST);
    refuse_direct_read(fd, cold);
    refuse_direct_read(fd, CAPACITY - 1);
    if (mixed_head) refuse_direct_read(fd, FIRST + 2);
    puts("CUT-MINORITY-DIRECT-REFUSED");
    if (fflush(stdout)) fail("publish minority refusal", cold);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-AFTER-MAJORITY\n"))
        return 2;
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    direct_block(fd, CAPACITY - 1, 0, hole);
    if (mixed_head) {
        mixed_pattern(1);
        direct_block(fd, FIRST + 2, 0, expected);
    }
    puts("CUT-MINORITY-WARM-EXACT");
    if (fflush(stdout)) fail("publish restored warm read", FIRST);
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "READ-COLD-AGAIN\n"))
        return 2;
    pattern(cold);
    direct_block(fd, cold, 0, expected);
    if (close(fd)) fail("close direct Linux reader", FIRST);
    puts("CUT-MINORITY-COLD-EXACT");
    return 0;
}
static void *read_after_election(void *arg) {
    int fd = *(const int *)arg;
    const unsigned char hole[BLOCK] = {0};
    for (unsigned i = 0; i < 32; ++i) {
        direct_block(fd, FIRST, 0, expected);
        direct_block(fd, FIRST + 1, 0, hole);
    }
    return NULL;
}
static int writer_leader_cut(const char *disk) {
    int fd = open(disk, O_RDWR | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open direct Linux disk", FIRST);
    pattern(FIRST);
    direct_block(fd, FIRST, 1, expected);
    if (fsync(fd)) fail("flush guard", FIRST);
    puts("CUT-WRITER-LEADER-ARM");
    if (fflush(stdout)) fail("publish guard marker", FIRST);
    char command[32];
    if (!fgets(command, sizeof(command), stdin) || strcmp(command, "IO-AFTER-WRITER-LEADER\n"))
        return 2;

    const unsigned char hole[BLOCK] = {0};
    direct_block(fd, FIRST, 0, expected);
    direct_block(fd, FIRST + 1, 0, hole);
    pthread_t workers[4];
    for (unsigned i = 0; i < 4; ++i) {
        int rc = pthread_create(&workers[i], NULL, read_after_election, &fd);
        if (rc) { errno = rc; fail("start direct reader", FIRST); }
    }
    for (unsigned i = 0; i < 4; ++i) {
        int rc = pthread_join(workers[i], NULL);
        if (rc) { errno = rc; fail("join direct reader", FIRST); }
    }
    puts("CUT-WRITER-LEADER-READ-EXACT");
    pattern(FIRST + 1);
    direct_block(fd, FIRST + 1, 1, expected);
    if (fsync(fd)) fail("flush after election", FIRST + 1);
    direct_block(fd, FIRST + 1, 0, expected);
    pattern(FIRST);
    direct_block(fd, FIRST, 0, expected);
    if (close(fd)) fail("close direct Linux disk", FIRST);
    puts("CUT-WRITER-LEADER-DIRECT-DONE");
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
static int fuse_payload(const char *path) {
    enum { SIZE = 65536 };
    unsigned char payload[SIZE], want[SIZE];
    int expected_fd = open(path, O_RDONLY | O_CLOEXEC);
    if (expected_fd < 0 || pread(expected_fd, want, SIZE, 0) != SIZE || close(expected_fd))
        fail("read FUSE oracle", 0);
    /* FD 3 belongs to init so its open file outlives the read and status probe. */
    if (pread(3, payload, SIZE, 0) != SIZE || memcmp(payload, want, SIZE))
        fail("read exact FUSE payload", 0);
    return 0;
}
/* FD 4 belongs to init, so both kernel locks survive helper exit. */
static int hold_peer_cells(off_t count) {
    struct flock range = {.l_type = F_WRLCK, .l_whence = SEEK_SET, .l_len = count};
    if (flock(4, LOCK_SH | LOCK_NB) || fcntl(4, F_OFD_SETLK, &range))
        fail("occupy host peer RAM cells", 0);
    return 0;
}

static int check_last_peer_cell(const char *path, short expected) {
    int fd = open(path, O_RDWR | O_CLOEXEC);
    struct flock range = {.l_type = F_WRLCK, .l_whence = SEEK_SET,
                          .l_start = PEER_CELLS - 1, .l_len = 1};
    if (fd < 0 || fcntl(fd, F_OFD_GETLK, &range) || range.l_type != expected || close(fd))
        fail("check last host peer RAM cell", 0);
    if (expected == F_WRLCK && (range.l_pid != -1 || range.l_len == 0))
        fail("last cell is not held by a finite OFD lock", 0);
    return 0;
}

int main(int argc, char **argv) {
    long_fragments = getenv("TIDEFS_FIXTURE_LONG_FRAGMENTS") != NULL;
    if (argc == 3 && !strcmp(argv[1], "write-zeroout"))
        return zeroout(argv[2], 0);
    if (argc == 3 && !strcmp(argv[1], "read-zeroout"))
        return zeroout(argv[2], 1);
    if (argc == 3 && !strcmp(argv[1], "fuse-payload"))
        return fuse_payload(argv[2]);
    /* FD 4 belongs to init, so its slot stays held after this helper exits. */
    if (argc == 2 && !strcmp(argv[1], "hold-cache-slot"))
        return flock(4, LOCK_EX | LOCK_NB) ? 1 : 0;
    if (argc == 2 && !strcmp(argv[1], "check-cache-slot-held"))
        return flock(4, LOCK_EX | LOCK_NB) < 0 && errno == EWOULDBLOCK ? 0 : 1;
    if (argc == 2 && !strcmp(argv[1], "hold-all-peer-cells"))
        return hold_peer_cells(PEER_CELLS);
    if (argc == 2 && !strcmp(argv[1], "hold-peer-prefix"))
        return hold_peer_cells(PEER_CELLS - 1);
    if (argc == 3 && !strcmp(argv[1], "last-peer-cell-held"))
        return check_last_peer_cell(argv[2], F_WRLCK);
    if (argc == 3 && !strcmp(argv[1], "last-peer-cell-free"))
        return check_last_peer_cell(argv[2], F_UNLCK);
    if (argc == 3 && !strcmp(argv[1], "writer-leader-cut"))
        return writer_leader_cut(argv[2]);
    if (argc == 3 && !strcmp(argv[1], "dead-source-read"))
        return cold_fault_read(argv[2], 0);
    if (argc == 3 && !strcmp(argv[1], "warm-then-refuse"))
        return cold_fault_read(argv[2], 1);
    if (argc == 3 && !strcmp(argv[1], "source-connect-refused"))
        return source_connect_refused(argv[2]);
    if (argc == 3 && !strcmp(argv[1], "minority-writer-read")) {
        int fd = open(argv[2], O_RDWR | O_DIRECT | O_CLOEXEC);
        if (fd < 0) fail("open direct Linux writer", FIRST);
        refuse_direct_read(fd, FIRST);
        if (close(fd)) fail("close direct Linux writer", FIRST);
        return 0;
    }
    if (argc == 4 && !strcmp(argv[1], "write-mixed") &&
        (!strcmp(argv[3], "head") || !strcmp(argv[3], "tail")))
        return write_mixed(argv[2], !strcmp(argv[3], "head"));
    if (argc == 5 && !strcmp(argv[1], "minority-reader") &&
        !strcmp(argv[3], "2") && !strcmp(argv[4], "head"))
        return minority_reader(argv[2], 2, 1);
    if (argc >= 3 && argc <= 5 && !strcmp(argv[1], "source-returned"))
        return source_returned(argv[2], argc >= 4 ? argv[3] : NULL, argc == 5 ? argv[4] : NULL, 0);
    if (argc == 3 && !strcmp(argv[1], "source-returned-pair"))
        return source_returned(argv[2], "local", "tail", 1);
    if (argc == 4 && (!strcmp(argv[1], "time-direct-first") || !strcmp(argv[1], "time-direct-repeat"))) {
        char *end;
        unsigned long blocks = strtoul(argv[3], &end, 10);
        if (blocks != 3 || *end) return 2;
        return time_direct_reads(argv[2], blocks, !strcmp(argv[1], "time-direct-first") ? 1 : 16);
    }
    if (argc == 4 && (!strcmp(argv[1], "window-wide") || !strcmp(argv[1], "window-split") ||
                      !strcmp(argv[1], "range-exact") || !strcmp(argv[1], "time-wide"))) {
        char *end;
        unsigned long blocks = strtoul(argv[3], &end, 10);
        if (*end || blocks != 2) return 2;
        const int range = !strcmp(argv[1], "range-exact");
        return read_window(argv[2], blocks, strcmp(argv[1], "window-split") != 0,
                           (range ? 8 : 32) * BLOCK,
                           !strcmp(argv[1], "time-wide") ? WINDOW_SAMPLES : 1);
    }
    if (argc == 5 && !strcmp(argv[1], "sibling-paced"))
        return paced_window(argv[2], argv[3], argv[4], 0);
    if (argc == 5 && !strcmp(argv[1], "sibling-diagnose"))
        return paced_window(argv[2], argv[3], argv[4], 1);
    if (argc == 4 && !strcmp(argv[1], "sibling-load"))
        return sibling_load(argv[2], argv[3], 0);
    if (argc == 4 && !strcmp(argv[1], "sibling-recall"))
        return sibling_load(argv[2], NULL, 1);
    if (argc == 4 && !strcmp(argv[1], "range-recover") && !strcmp(argv[3], "2"))
        return range_recover(argv[2]);
    if (argc == 4 && !strcmp(argv[1], "range-refuse")) {
        _Alignas(BLOCK) unsigned char page[8 * BLOCK];
        int fd = open(argv[2], O_RDONLY | O_DIRECT | O_CLOEXEC);
        if (fd < 0) fail("open range reader", FIRST);
        memset(page, 0x55, sizeof(page));
        if (pread(fd, page, sizeof(page), (off_t)(FIRST - 1) * BLOCK) != -1 || errno != EIO)
            fail("expected range EIO", FIRST);
        for (size_t i = 0; i < sizeof(page); ++i) {
            if (page[i] != 0x55) { errno = EILSEQ; fail("partial range published", FIRST); }
        }
        if (close(fd)) fail("close range reader", FIRST);
        return 0;
    }
    if (argc != 4) return 2;
    require_eio = !strcmp(argv[1], "refuse-eio");
    fault_read = require_eio || !strcmp(argv[1], "refuse");
    int read_one = !strcmp(argv[1], "read-one");
    int write_one = !strcmp(argv[1], "write-one");
    int sweep = !strcmp(argv[1], "read-sweep");
    int direct_one = !strcmp(argv[1], "direct-one");
    int direct_sweep = !strcmp(argv[1], "direct-sweep");
    int direct_refuse = !strcmp(argv[1], "direct-refuse-eio");
    int successor_probe = !strcmp(argv[1], "successor-read-probe");
    int minority_write = !strcmp(argv[1], "minority-write");
    int minority_read = !strcmp(argv[1], "minority-reader");
    int reader_leader = !strcmp(argv[1], "reader-leader-cut");
    if (!fault_read && !read_one && !write_one && !sweep && !minority_write && !minority_read &&
        !direct_one && !direct_sweep && !direct_refuse && !successor_probe && !reader_leader &&
        strcmp(argv[1], "write") && strcmp(argv[1], "read")) return 2;
    int write = !strcmp(argv[1], "write");
    const char *path = argv[2];
    char *end;
    unsigned long count = strtoul(argv[3], &end, 10);
    if (!count || count > 1024 || *end) return 2;
    if (successor_probe) return successor_read_probe(path, count);
    if (minority_read) return count < 2 ? 2 : minority_reader(path, count, 0);
    if (reader_leader) return count < 2 ? 2 : reader_leader_cut(path, count);
    if (direct_refuse) {
        int fd = open(path, O_RDONLY | O_DIRECT | O_CLOEXEC);
        if (fd < 0) fail("open direct Linux reader", FIRST);
        refuse_direct_read(fd, FIRST + count - 1);
        if (close(fd)) fail("close direct Linux reader", FIRST);
        return 0;
    }
    if (direct_one || direct_sweep) {
        int fd = open(path, O_RDONLY | O_DIRECT | O_CLOEXEC);
        if (fd < 0) fail("open direct Linux reader", FIRST);
        for (unsigned long i = direct_one ? count - 1 : 0; i < count; ++i) {
            pattern(FIRST + i);
            direct_block(fd, FIRST + i, 0, expected);
        }
        if (close(fd)) fail("close direct Linux reader", FIRST);
        printf("CUT-EXACT %s %lu\n", argv[1], count);
        return 0;
    }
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
