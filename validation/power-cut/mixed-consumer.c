/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fs.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

enum { PAGE = 4096, FILE_PAGES = 80, VOLUME_PAGES = 2048 };
static int prefix_warmed;
static unsigned char got[PAGE] __attribute__((aligned(PAGE)));
static unsigned char expected[PAGE] __attribute__((aligned(PAGE)));
static void fail(const char *s) { perror(s); exit(1); }
static void fill_page(unsigned char *data, unsigned key) {
    uint32_t x = key;
    for (size_t i = 0; i < PAGE; ++i) {
        x ^= x << 13; x ^= x >> 17; x ^= x << 5; data[i] = x;
    }
}
static void fill(unsigned key) { fill_page(expected, key); }
static void put(int fd, int page, unsigned key) {
    fill(key); if (pwrite(fd, expected, PAGE, (off_t)page * PAGE) != PAGE) fail("pwrite");
}
static void barrier(int fd) { if (fsync(fd) < 0) fail("fsync"); }
static void verify_page(int fd, int volume, int later, int p) {
    unsigned key = 0;
    if (volume && p == 3) key = prefix_warmed ? 1337 : 31;
    if (volume && p == 257) key = 32;
    if (!volume && p == 0) key = 11;
    if (!volume && p == FILE_PAGES-1) key = 12;
    if (p == 47 && later == 1) key = volume ? 34 : 14;
    if (p == 47 && later == 2) key = volume ? 83 : 81;
    fill(key);
    if (pread(fd, got, PAGE, (off_t)p * PAGE) != PAGE) fail("pread");
    if (memcmp(expected, got, PAGE)) {
        fprintf(stderr, "%s byte mismatch at page %d, stage %d\n", volume?"volume":"file", p, later); exit(1);
    }
}
static void verify(int fd, int volume, int later) {
    for (int p = 0; p < (volume ? VOLUME_PAGES : FILE_PAGES); ++p)
        verify_page(fd, volume, later, p);
}
/* One 64 KiB immutable payload is split by seven odd-block overwrites.
 * Discard the last block and keep an independent guard in the next leaf. */
#define SPAN_SENTINEL "TideFS span base receipt a654"
static unsigned char span_expected[16 * PAGE] __attribute__((aligned(PAGE)));
static unsigned char span_got[sizeof span_expected] __attribute__((aligned(PAGE)));
static void span_range(int fd, int seed) {
    for (unsigned p = 0; p < 16; ++p) {
        fill(1234 + p);
        memcpy(span_expected + p * PAGE, expected, PAGE);
    }
    memcpy(span_expected, SPAN_SENTINEL, sizeof SPAN_SENTINEL);
    if (seed) {
        if (pwrite(fd, span_expected, sizeof span_expected, 0) != sizeof span_expected)
            fail("write base payload");
        put(fd, 257, 112);
        barrier(fd);
    }
    for (unsigned p = 1; p < 15; p += 2) {
        if (seed) put(fd, p, 4321 + p);
        fill(4321 + p);
        memcpy(span_expected + p * PAGE, expected, PAGE);
    }
    memset(span_expected + 15 * PAGE, 0, PAGE);
    if (seed) {
        uint64_t discard[] = {15 * PAGE, PAGE};
        if (ioctl(fd, BLKDISCARD, discard)) fail("discard tail block");
        barrier(fd);
        return;
    }
    int arm = open("/count-span-raw", O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (arm < 0 || close(arm)) fail("arm raw read observation");
    if (pread(fd, span_got, sizeof span_got, 0) != sizeof span_got)
        fail("read fragmented spans");
    if (unlink("/count-span-raw")) fail("disarm raw read observation");
    if (memcmp(span_expected, span_got, sizeof span_got)) {
        fputs("fragmented volume read disagrees with synced bytes or hole\n", stderr);
        exit(1);
    }
    fill(112);
    if (pread(fd, got, PAGE, 257 * PAGE) != PAGE) fail("read independent guard");
    if (memcmp(expected, got, PAGE)) { fputs("wrong guard bytes\n", stderr); exit(1); }
    puts("M2:volume-fragment-spans-exact");
    struct timespec begin, end;
    if (clock_gettime(CLOCK_MONOTONIC, &begin)) fail("start read timer");
    const unsigned samples = 128;
    for (unsigned i = 0; i < samples; ++i) {
        if (pread(fd, span_got, sizeof span_got, 0) != sizeof span_got)
            fail("repeat fragmented read");
        if (memcmp(span_expected, span_got, sizeof span_got)) { fputs("wrong repeated bytes\n", stderr); exit(1); }
    }
    if (clock_gettime(CLOCK_MONOTONIC, &end)) fail("stop read timer");
    double t = (end.tv_sec - begin.tv_sec) + (end.tv_nsec - begin.tv_nsec) / 1e9;
    printf("M2:volume-fragment-read-ops-per-sec %.1f\n", samples / t);
}

static void verify_pressure(int fd, int volume, unsigned done, unsigned held_key) {
    const int pages = volume ? VOLUME_PAGES : FILE_PAGES;
    for (int p = 0; p < pages; ++p) {
        unsigned key = 0;
        if (volume && p == 3) key = 31;
        if (volume && p == 257) key = 32;
        if (!volume && p == 0) key = 11;
        if (!volume && p == FILE_PAGES - 1) key = 12;
        if (p >= 16 && p < 48) {
            unsigned first = (unsigned)p - 16;
            if (done > first) key = 1000 + first + ((done - 1 - first) / 32) * 32;
        }
        if (held_key && p == (volume ? 300 : 5)) key = held_key;
        fill(key);
        if (pread(fd, got, PAGE, (off_t)p * PAGE) != PAGE) fail("read pressure prefix");
        if (memcmp(expected, got, PAGE)) {
            fprintf(stderr, "%s pressure prefix differs at page %d after %u syncs\n",
                    volume ? "volume" : "file", p, done);
            exit(1);
        }
    }
}

static const char *pressure_op(int fd, unsigned done) {
    fill(1000 + done);
    ssize_t n = pwrite(fd, expected, PAGE, (off_t)(16 + done % 32) * PAGE);
    if (n == -1 && errno == ENOSPC) return "write";
    if (n != PAGE) fail("pressure pwrite");
    if (fsync(fd) == -1) {
        if (errno == ENOSPC) return "fsync";
        fail("pressure fsync");
    }
    return NULL;
}

/* Keep one accepted write out of the selected root while its sibling syncs. */
static void hold_during_sibling_pressure(int f, int v, int hold_volume,
                                        unsigned *volumes, unsigned *files, int catalog, const char *first) {
    const char *action = catalog ? getenv("M2_CATALOG_ACTION") : NULL;
    if (catalog && !action) fail("missing catalog pressure action");
    const int fs_snapshot = action && !strcmp(action, "filesystem-snapshot");
    const int mirror_catalog = catalog && getenv("M2_MIXED_PRESSURE_MIRROR");
    const int fill_with_sibling = !mirror_catalog || !strcmp(action, "rename") ||
                                    !strcmp(action, "property") || !strcmp(action, "destroy") ||
                                    !strcmp(action, "volume-destroy");
    const unsigned warm = mirror_catalog ? 128 : 544;
    while (*volumes < warm) {
        const char *stopped = pressure_op(v, *volumes);
        if (stopped) {
            fprintf(stderr, "M2:mixed-warm-refused ublk-%s %u %u\n", stopped, *volumes, *files);
            fail("pressure before held write");
        }
        if (++*volumes % 8 == 0) {
            if (pressure_op(f, *files)) fail("pressure before held write");
            ++*files;
        }
    }
    if (first) {
        // Both descriptors stay open with distinct unsynced writes. Only
        // catalog work may consume space before the first barrier.
        const unsigned prefill = mirror_catalog ? 480 : 1648;
        while (*volumes < prefill) {
            if (pressure_op(v, *volumes)) fail("pressure before holding both writes");
            ++*volumes;
        }
        put(f, 5, 37251);
        put(v, 300, 37252);
        puts("M2:mixed-both-writes-accepted"); fflush(stdout);
        if (system("/catalog-pressure rename") != 0) fail("catalog with both writes held");
        const int file_first = !strcmp(first, "fuse");
        barrier(file_first ? f : v);
        printf("M2:mixed-first-synced %s\n", first); fflush(stdout);
        barrier(file_first ? v : f);
        printf("M2:mixed-both-synced %s %u %u\n", first, *volumes, *files);
        return;
    }
    // Approach the boundary with volume commits before holding a write on
    // this same descriptor. Snapshot attempts, not thousands of FUSE fsyncs,
    // then drive the mixed owner to its first administrative refusal.
    if (fs_snapshot) {
        const unsigned prefill = mirror_catalog ? warm : 1648;
        while (*volumes < prefill) {
            if (pressure_op(v, *volumes)) fail("pressure before held volume write");
            ++*volumes;
        }
        printf("M2:mixed-snapshot-prefill %u %u\n", *volumes, *files);
        fflush(stdout);
    }
    int held = hold_volume ? v : f, sibling = hold_volume ? f : v;
    unsigned *count = hold_volume ? files : volumes;
    const unsigned limit = hold_volume ? 512 : 4096;
    put(held, hold_volume ? 300 : 5, 37251);
    puts("M2:mixed-held-write-accepted"); fflush(stdout);
    if (action && !strcmp(action, "volume-destroy") && system("/catalog-pressure volume-destroy-control") != 0)
        fail("funded volume release");
    const char *stopped = NULL;
    while (fill_with_sibling && !fs_snapshot && *count < limit) {
        stopped = pressure_op(sibling, *count);
        if (stopped) break;
        ++*count;
    }
    // Refusal must happen before the sibling's write is admitted. Sync the
    // original held write on the same descriptor, before close or export.
    if (stopped && strcmp(stopped, "write")) fail("sibling refused an accepted write");
    if (catalog) {
        const char *command;
        if (!strcmp(action, "create")) command = "/catalog-pressure create";
        else if (!strcmp(action, "rename")) command = "/catalog-pressure rename";
        else if (!strcmp(action, "property")) command = "/catalog-pressure property";
        else if (!strcmp(action, "destroy")) command = "/catalog-pressure destroy";
        else if (!strcmp(action, "volume-destroy")) command = "/catalog-pressure volume-destroy";
        else if (!strcmp(action, "volume")) command = "/catalog-pressure volume";
        else if (!strcmp(action, "clone")) command = "/catalog-pressure clone";
        else if (!strcmp(action, "snapshot")) command = "/catalog-pressure snapshot";
        else if (!strcmp(action, "resize")) command = "/catalog-pressure resize";
        else if (fs_snapshot) command = "/catalog-pressure filesystem-snapshot";
        else fail("invalid catalog pressure action");
        if (system(command) != 0) fail("catalog pressure");
    }
    barrier(held);
    printf("M2:mixed-held-write-synced %s %u %u %s\n",
           hold_volume ? "ublk" : "fuse", *volumes, *files,
           fs_snapshot ? "snapshot-refused" : !fill_with_sibling ? "catalog-refused" :
           stopped ? "write-refused" : "limit");
}

static int mixed_pressure(int writing, const char *prefix, int held, int catalog) {
    const int mode = (writing ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW;
    int f = open("/mnt/data", mode), v = open(getenv("M2_MIXED_DISK"), mode);
    if (f < 0 || v < 0) fail("open pressure carriers");
    uint64_t len = 0;
    struct stat st;
    if (ioctl(v, BLKGETSIZE64, &len) || len != (uint64_t)VOLUME_PAGES*PAGE) fail("pressure volume geometry");
    if (fstat(f, &st) || st.st_size != FILE_PAGES*PAGE) fail("pressure file geometry");
    unsigned volumes = 0, files = 0;
    const char *first = getenv("M2_RENAME_SYNC_FIRST");
    if (first && strcmp(first, "fuse") && strcmp(first, "ublk")) return 2;
    if (writing && held >= 0) {
        hold_during_sibling_pressure(f, v, held, &volumes, &files, catalog, first);
    } else if (writing) {
        const char *stopped = NULL;
        int file = 0;
        // Bounded reuse workload: 32 pages on each open carrier. Every
        // write we count has crossed its actual product fsync boundary.
        while (volumes < 4096) {
            stopped = pressure_op(v, volumes);
            if (stopped) break;
            if (++volumes % 8 == 0) {
                stopped = pressure_op(f, files);
                if (stopped) { file = 1; break; }
                ++files;
            }
        }
        if (!stopped) {
            puts("M2:mixed-pressure-completed-without-refusal");
        } else {
            printf("M2:mixed-pressure-refused %s-%s %u %u\n", file ? "fuse" : "ublk", stopped, volumes, files);
        }
        fflush(stdout);
    } else {
        char tail;
        if (sscanf(prefix, "%u:%u%c", &volumes, &files, &tail) != 2 || volumes > 4096 || files > (held >= 0 ? 512 : volumes / 8))
            return 2;
    }
    verify_pressure(f, 0, files, first || held == 0 ? 37251 : 0);
    verify_pressure(v, 1, volumes, first ? 37252 : held == 1 ? 37251 : 0);
    if (first) printf("M2:mixed-both-exact %s\n", first);
    printf("M2:mixed-pressure-exact %u %u\n", volumes, files);
    if (close(v) || close(f)) fail("close pressure consumers");
    return 0;
}

static void sustained_check(int fd, int page, unsigned key) {
    fill(key);
    if (pread(fd, got, PAGE, (off_t)page * PAGE) != PAGE) fail("sustained pread");
    if (memcmp(expected, got, PAGE)) {
        fprintf(stderr, "sustained mismatch: fd %d page %d key %u\n", fd, page, key);
        exit(1);
    }
}

static void sustained_check_saved_disk(int fd) {
    for (int p = 0; p < 32; ++p) sustained_check(fd, p, 100 + p);
    sustained_check(fd, 48, 0);
}

static int sustained_open(const char *path, int flags) {
    int fd = open(path, flags | O_NOFOLLOW, 0600);
    if (fd < 0) fail(path);
    return fd;
}

static void sustained_put(int fd, int page, unsigned key) {
    put(fd, page, key);
    barrier(fd);
}

static uint64_t now_ns(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) fail("clock_gettime");
    return (uint64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static void wait_until(uint64_t ns) {
    if (now_ns() >= ns) return;
    struct timespec when = { .tv_sec = ns / 1000000000, .tv_nsec = ns % 1000000000 };
    int rc;
    do { rc = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &when, NULL); } while (rc == EINTR);
    if (rc) { errno = rc; fail("wait for scheduled offer"); }
}

struct write_timing {
    uint64_t write_start, sync_start, reply;
};

struct stream {
    uint64_t *samples;
    struct write_timing *write_timings;
    uint64_t first, last, max_gap;
    unsigned count;
};

static int churn_put(int fd, unsigned char *data, int page, unsigned key, struct stream *s,
                     int allow_refusal) {
    fill_page(data, key);
    uint64_t start = s->samples ? now_ns() : 0;
    ssize_t written = pwrite(fd, data, PAGE, (off_t)page * PAGE);
    if (written == -1 && errno == ENOSPC && allow_refusal) return 1;
    if (written != PAGE) fail("churn pwrite");
    uint64_t sync = s->write_timings ? now_ns() : 0;
    barrier(fd);
    if (!s->samples) return 0;
    uint64_t end = now_ns();
    if (s->write_timings)
        s->write_timings[s->count] = (struct write_timing){start, sync, end};
    if (!s->count) s->first = start;
    if (end - s->last > s->max_gap) s->max_gap = end - s->last;
    s->last = end;
    s->samples[s->count++] = end - start;
    return 0;
}

static int compare_ns(const void *a, const void *b) {
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

static uint64_t nearest_p95(uint64_t *samples, unsigned count) {
    qsort(samples, count, sizeof(*samples), compare_ns);
    return samples[(count * 95 + 99) / 100 - 1];
}

static void report_stream(const char *name, struct stream *s) {
    uint64_t p95 = nearest_p95(s->samples, s->count);
    printf("M2:mixed-%s %u %" PRIu64 " %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
           name, s->count, s->first, s->last, p95, s->max_gap);
}

// Attribute only time after the last file reply. An in-progress volume
// syscall contributes just its suffix; idle time is not a storage phase.
static uint64_t after_boundary(uint64_t boundary, uint64_t start, uint64_t end) {
    uint64_t begin = start > boundary ? start : boundary;
    return end > begin ? end - begin : 0;
}

static void report_volume_tail(const struct stream *volume, uint64_t boundary) {
    uint64_t write = 0, sync = 0, previous = volume->first;
    unsigned remaining = 0;
    const char *path = getenv("M2_VOLUME_SYNC_WINDOWS");
    FILE *windows = path ? fopen(path, "wx") : NULL;
    if (path && !windows) fail("open volume sync windows");
    for (unsigned i = 0; i < volume->count; ++i) {
        struct write_timing t = volume->write_timings[i];
        if (previous > t.write_start || t.write_start > t.sync_start || t.sync_start > t.reply) {
            fputs("invalid serial volume timing\n", stderr);
            exit(1);
        }
        previous = t.reply;
        if (windows && fprintf(windows, "sync-window %" PRIu64 " %" PRIu64 "\n",
                               t.sync_start, t.reply) < 0)
            fail("write volume sync window");
        if (t.reply <= boundary) continue;
        ++remaining;
        write += after_boundary(boundary, t.write_start, t.sync_start);
        sync += after_boundary(boundary, t.sync_start, t.reply);
    }
    if (windows && fclose(windows)) fail("close volume sync windows");
    printf("M2:mixed-volume-tail %u %" PRIu64 " %" PRIu64 "\n", remaining, write, sync);
}

struct file_churn {
    int fd;
    unsigned count;
    atomic_uint synced;
    struct stream timing;
    uint64_t offer_start, period, *offer_samples, *dispatch_samples;
    unsigned missed;
    int allow_refusal, refused;
    atomic_int stop;
};

static void *churn_file(void *arg) {
    struct file_churn *file = arg;
    unsigned char data[PAGE] __attribute__((aligned(PAGE)));
    for (unsigned i = 0; i < file->count; ++i) {
        if (file->allow_refusal && atomic_load(&file->stop)) break;
        uint64_t offer = file->offer_start + i * file->period;
        if (file->period) wait_until(offer);
        if (churn_put(file->fd, data, 0, 0x20000 + i, &file->timing, file->allow_refusal)) {
            file->refused = 1;
            atomic_store(&file->stop, 1);
            break;
        }
        if (file->period) {
            uint64_t elapsed = file->timing.last - offer;
            file->offer_samples[i] = elapsed;
            file->dispatch_samples[i] = elapsed - file->timing.samples[i];
            if (elapsed > file->period) ++file->missed;
        }
        atomic_store(&file->synced, i + 1);
    }
    return NULL;
}

static void sustained_check_either(int fd, int page, unsigned old, unsigned next) {
    if (old == next) {
        sustained_check(fd, page, old);
        return;
    }
    if (pread(fd, got, PAGE, (off_t)page * PAGE) != PAGE) fail("read uncertain page");
    fill(old);
    if (!memcmp(expected, got, PAGE)) return;
    fill(next);
    if (memcmp(expected, got, PAGE)) {
        fprintf(stderr, "invalid recovered in-flight page %d\n", page);
        exit(1);
    }
}

static int sustained(int argc, char **argv) {
    const char *verb = argv[1] + strlen("sustained-");
    if (argc == 2 && !strcmp(verb, "clock")) {
        printf("%" PRIu64 "\n", now_ns());
        return fflush(stdout) != 0;
    }
    if (argc == 3 && !strcmp(verb, "mixed-file")) {
        int fd = sustained_open(argv[2], O_RDONLY);
        struct stat st;
        if (fstat(fd, &st)) fail("stat recovered file");
        if (st.st_size != PAGE) return 1;
        sustained_check(fd, 0, 0x20000 + 1535);
        return 0;
    }
    if (argc == 3 && !strcmp(verb, "saved-file")) {
        sustained_check(sustained_open(argv[2], O_RDONLY), 0, 7);
        return 0;
    }
    if (argc == 3 && !strcmp(verb, "rolled-back")) {
        sustained_check_saved_disk(sustained_open(argv[2], O_RDONLY | O_DIRECT));
        return 0;
    }
    if (argc == 4 && (!strcmp(verb, "inventory-churn") || !strcmp(verb, "reclaim-churn"))) {
        int v = sustained_open(argv[2], O_RDWR | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDWR);
        int clone = sustained_open(argv[3], O_RDONLY | O_DIRECT);
        sustained_check_saved_disk(clone);
        if (!strcmp(verb, "inventory-churn") &&
            close(open("/sustained-inventory-cut", O_WRONLY | O_CREAT | O_EXCL, 0600)))
            fail("arm first inventory cut");
        // One operation can be outstanding at the selector cut. Announce both
        // edges so cold recovery checks exact bytes outside that one page.
        for (unsigned i = 0; i < 2048; ++i) {
            int file = i % 4 == 3;
            unsigned write = file ? i / 4 : i - i / 4;
            printf("M2:sustained-inventory-issued %u\n", i);
            if (fflush(stdout)) fail("announce issued write");
            sustained_put(file ? f : v, file ? 0 : write % 32, (file ? 0x20000 : 0x10000) + write);
            printf("M2:sustained-inventory-acked %u\n", i);
            if (fflush(stdout)) fail("announce synced write");
        }
        return 1;
    }
    if (argc == 5 && !strcmp(verb, "reclaim-retry")) {
        unsigned acked, issued;
        char trailing;
        if (sscanf(argv[4], "%4u:%4u%c", &acked, &issued, &trailing) != 2 || issued != acked + 1) return 2;
        int v = sustained_open(argv[2], O_RDWR | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDWR);
        int clone = sustained_open(argv[3], O_RDONLY | O_DIRECT);
        int file = acked % 4 == 3;
        unsigned write = file ? acked / 4 : acked - acked / 4;
        sustained_put(file ? f : v, file ? 0 : write % 32, (file ? 0x20000 : 0x10000) + write);
        sustained_check(file ? f : v, file ? 0 : write % 32, (file ? 0x20000 : 0x10000) + write);
        sustained_check_saved_disk(clone);
        printf("M2:reclaim-page-retry-acked %u\n", acked);
        return fflush(stdout) != 0;
    }
    if (argc == 5 && (!strcmp(verb, "inventory-live") || !strcmp(verb, "inventory-restored"))) {
        unsigned acked, issued;
        char trailing;
        if (sscanf(argv[4], "%4u:%4u%c", &acked, &issued, &trailing) != 2 ||
            issued > 2048 || issued < acked || issued > acked + 1) return 2;
        int restored = !strcmp(verb, "inventory-restored");
        int v = sustained_open(argv[2], O_RDONLY | O_DIRECT);
        int clone = sustained_open(argv[3], O_RDONLY | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDONLY);
        struct stat st;
        uint64_t vsize, csize;
        if (fstat(f, &st) || ioctl(v, BLKGETSIZE64, &vsize) || ioctl(clone, BLKGETSIZE64, &csize))
            fail("check recovered inventory sizes");
        if (st.st_size != PAGE || vsize != 1 << 20 || csize != vsize) return 1;
        unsigned files = acked / 4, writes = acked - files;
        unsigned old_file = files ? 0x20000 + files - 1 : 7;
        unsigned new_file = issued > acked && acked % 4 == 3 ? 0x20000 + files : old_file;
        sustained_check_either(f, 0, old_file, new_file);
        for (unsigned p = 0; p < (1 << 20) / PAGE; ++p) {
            unsigned saved = p < 32 ? 100 + p : 0;
            unsigned old = restored || p >= 32 || p >= writes
                ? saved : 0x10000 + p + (writes - 1 - p) / 32 * 32;
            unsigned next = !restored && issued > acked && acked % 4 != 3 && p == writes % 32
                ? 0x10000 + writes : old;
            sustained_check_either(v, p, old, next);
            sustained_check(clone, p, saved);
        }
        return 0;
    }
    if (argc == 5 && (!strcmp(verb, "refused-live") || !strcmp(verb, "refused-restored"))) {
        unsigned writes, files;
        char trailing;
        if (sscanf(argv[4], "%4u:%4u%c", &writes, &files, &trailing) != 2 ||
            !writes || writes >= 8192 || !files || files > 1536) return 2;
        int restored = !strcmp(verb, "refused-restored");
        int v = sustained_open(argv[2], O_RDONLY | O_DIRECT);
        int clone = sustained_open(argv[3], O_RDONLY | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDONLY);
        struct stat st;
        if (fstat(f, &st)) fail("stat recovered file");
        if (st.st_size != PAGE) return 1;
        for (int i = 0; i < 2; ++i) {
            uint64_t len;
            if (ioctl(i ? clone : v, BLKGETSIZE64, &len)) fail("get recovered volume size");
            if (len != 1 << 20) return 1;
        }
        sustained_check(f, 0, 0x20000 + files - 1);
        for (unsigned p = 0; p < (1 << 20) / PAGE; ++p) {
            unsigned saved = p < 32 ? 100 + p : 0;
            unsigned live = p < 32 && p < writes ? 0x10000 + p + (writes - 1 - p) / 32 * 32 : saved;
            sustained_check(v, p, restored ? saved : live);
            sustained_check(clone, p, saved);
        }
        return 0;
    }
    if (argc == 3 && !strcmp(verb, "seed")) {
        int v = sustained_open(argv[2], O_RDWR | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDWR | O_CREAT | O_EXCL);
        for (int p = 0; p < 32; ++p) sustained_put(v, p, 100 + p);
        sustained_put(f, 0, 7);
        int dir = sustained_open("/mnt", O_RDONLY | O_DIRECTORY);
        barrier(dir);
        return 0;
    }
    if (argc == 3 && !strcmp(verb, "pin-seed")) {
        int v = sustained_open(argv[2], O_RDWR | O_DIRECT);
        // Unlike the existing snapshot and clone, the scrub owns this birth.
        sustained_put(v, 0, 0x5ffff);
        return close(v) != 0;
    }
    if (argc != 5) return 2;
    const int clean = !strcmp(argv[4], "clean");
    const int refusal = !strcmp(argv[4], "concurrent-refusal");
    const int concurrent = clean || refusal || !strcmp(argv[4], "concurrent");
    if (!concurrent && strcmp(argv[4], "long") && strcmp(argv[4], "short")) return 2;
    enum { SHORT_WRITES = 12288 };
    const unsigned count = !strcmp(argv[4], "long") ? 65536 : SHORT_WRITES;
    int clone = sustained_open(argv[3], O_RDONLY | O_DIRECT);
    if (!strcmp(verb, "churn")) {
        int v = sustained_open(argv[2], O_RDWR | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDWR);
        const int pinned = access("/sustained-pinned", F_OK) == 0;
        const int pinned_to_cut = getenv("M2_PINNED_TO_CUT") != NULL;
        sustained_check_saved_disk(clone);
        struct file_churn file = { .fd = f, .count = count / 8, .allow_refusal = refusal };
        const char *period = getenv("M2_FILE_PERIOD_US");
        if (period) {
            if (!clean || !*period || strspn(period, "0123456789") != strlen(period)) return 2;
            unsigned long us = strtoul(period, NULL, 10);
            if (!us || us > 1000000) return 2;
            file.period = us * UINT64_C(1000);
        }
        struct stream volume = {0};
        uint64_t start = 0;
        pthread_t writer;
        unsigned overlap = 0;
        if (concurrent) {
            if (clean && (pinned || pinned_to_cut)) return 2;
            if (clean) {
                static uint64_t vs[SHORT_WRITES + 1], fs[SHORT_WRITES / 8];
                static struct write_timing writes[SHORT_WRITES + 1];
                volume.samples = vs;
                volume.write_timings = writes;
                file.timing.samples = fs;
                start = now_ns();
                if (file.period) {
                    static uint64_t offers[SHORT_WRITES / 8], dispatch[SHORT_WRITES / 8];
                    start += 50000000; // Allow both writers to start before the common offer.
                    file.offer_start = start;
                    file.offer_samples = offers;
                    file.dispatch_samples = dispatch;
                }
                volume.last = file.timing.last = start;
            }
            int rc = pthread_create(&writer, NULL, churn_file, &file);
            if (rc) { errno = rc; fail("start file writer"); }
            if (file.period) wait_until(start);
        }
        unsigned writes = 0;
        int volume_refused = 0;
        for (unsigned i = 0; i < count; ++i) {
            if (refusal && atomic_load(&file.stop)) break;
            unsigned before = concurrent ? atomic_load(&file.synced) : 0;
            if (churn_put(v, expected, i % 32, 0x10000 + i, &volume, refusal)) {
                volume_refused = 1;
                atomic_store(&file.stop, 1);
                break;
            }
            ++writes;
            if (concurrent) {
                if (atomic_load(&file.synced) > before) ++overlap;
            } else if (i % 8 == 7) sustained_put(f, 0, 0x20000 + i / 8);
            if (i + 1 == 8192) {
                if (refusal) {
                    fputs("no early overwrite refusal before the allocation boundary\n", stderr);
                    return 1;
                }
                churn_put(v, expected, 48, 0x3ffff, &volume, 0);
                sustained_check(v, 48, 0x3ffff);
                sustained_check(clone, 48, 0);
                if (pinned) {
                    if (getenv("M2_SUSTAINED_PINNED_MIRROR") && system("/release-cursor sustained-mirror-inventory"))
                        fail("no paired inventory while scrub was held");
                    puts("M2:sustained-pinned-allocated while scrub held"); fflush(stdout);
                    if (!pinned_to_cut && system("/release-cursor finish-scrub 32"))
                        fail("finish detached scrub");
                }
            }
            if (!concurrent && i % 2048 == 2047) {
                printf("M2:mixed-progress %u\n", i + 1);
                fflush(stdout);
            }
        }
        if (concurrent) {
            int rc = pthread_join(writer, NULL);
            if (rc) { errno = rc; fail("join file writer"); }
            if (refusal) {
                unsigned files = atomic_load(&file.synced);
                if ((!volume_refused && !file.refused) || !overlap || !writes || !files) return 1;
                if (pinned_to_cut && system("/release-cursor held-scrub")) fail("scrub not held at refusal");
                if (pinned && !pinned_to_cut && system("/release-cursor finish-scrub 32"))
                    fail("finish detached scrub at refusal");
                printf("M2:mixed-overwrite-refused %u %u %d %d\n",
                       writes, files, volume_refused, file.refused);
                if (fflush(stdout)) fail("announce acknowledged prefix");
                for (;;) pause();
            }
            if (!overlap) {
                fputs("no file sync observed during a volume overwrite\n", stderr);
                return 1;
            }
            if (clean) {
                if (close(f) || close(v) || close(clone)) fail("close churn descriptors");
                if (volume.count != count + 1 || file.timing.count != file.count) return 1;
                // The caller captures this in RAM, not on the serial console.
                printf("M2:mixed-start %" PRIu64 " %u\n", start, overlap);
                report_volume_tail(&volume, file.timing.last);
                report_stream("volume-sync", &volume);
                report_stream("file-sync", &file.timing);
                if (file.period) {
                    uint64_t p95 = nearest_p95(file.offer_samples, file.count);
                    uint64_t dispatch = nearest_p95(file.dispatch_samples, file.count);
                    printf("M2:mixed-file-offers %u %" PRIu64 " %" PRIu64 " %" PRIu64 " %u\n",
                           file.count, file.period, p95, dispatch, file.missed);
                }
                return fflush(stdout) != 0;
            }
            if (pinned_to_cut && system("/release-cursor held-scrub")) fail("scrub not held at cut");
            // Count the extra allocation. No final readback, close or drain before the cut.
            printf("M2:mixed-concurrent-ack %u %u synced overlap=%u\n",
                   count + 1, atomic_load(&file.synced), overlap);
            fflush(stdout);
            for (;;) pause();
        }
        for (int p = 0; p < 32; ++p) sustained_check(v, p, 0x10000 + count - 32 + p);
        sustained_check(v, 48, 0x3ffff);
        sustained_check(f, 0, 0x20000 + count / 8 - 1);
        sustained_check_saved_disk(clone);
        if (pinned_to_cut && system("/release-cursor held-scrub")) fail("scrub not held at cut");
        printf("M2:mixed-sustained-ack %u %u\n", count, count / 8);
        fflush(stdout);
        for (;;) pause(); /* guest cut with all three data descriptors open */
    }
    if (!strcmp(verb, "live")) {
        int v = sustained_open(argv[2], O_RDONLY | O_DIRECT);
        int f = sustained_open("/mnt/data", O_RDONLY);
        sustained_check(f, 0, 0x20000 + count / 8 - 1);
        if (clean) printf("M2:mixed-first-read %" PRIu64 "\n", now_ns());
        if (concurrent) {
            struct stat st;
            if (fstat(f, &st)) fail("stat recovered file");
            if (st.st_size != PAGE) {
                fputs("wrong recovered file length\n", stderr);
                return 1;
            }
            // The guest creates a 1 MiB volume. Check every untouched page.
            for (int p = 32; p < (1 << 20) / PAGE; ++p) {
                if (p == 48) continue;
                sustained_check(v, p, 0);
                sustained_check(clone, p, 0);
            }
        }
        for (int p = 0; p < 32; ++p) sustained_check(v, p, 0x10000 + count - 32 + p);
        sustained_check(v, 48, 0x3ffff);
        sustained_check_saved_disk(clone);
        return 0;
    }
    return 2;
}

enum {
    RELEASE_PAGES = 16, RELEASE_BYTES = RELEASE_PAGES * PAGE,
    RELEASE_VICTIM_GROUPS = 120, RELEASE_SPLIT = 72, RELEASE_PREFILL = 97, RELEASE_BASE_PAGE = 320,
};
static unsigned char release_payload[RELEASE_BYTES] __attribute__((aligned(PAGE)));

static void release_payload_for(unsigned key) {
    for (unsigned p = 0; p < RELEASE_PAGES; ++p) {
        fill(key + p);
        memcpy(release_payload + p * PAGE, expected, PAGE);
    }
}

static const char *release_write(int fd, unsigned page, unsigned key) {
    release_payload_for(key);
    const ssize_t n = pwrite(fd, release_payload, sizeof release_payload, (off_t)page * PAGE);
    if (n == -1 && errno == ENOSPC) return "pwrite";
    if (n != sizeof release_payload) fail("release pressure pwrite");
    if (fsync(fd) == -1) {
        if (errno == ENOSPC) return "fsync";
        fail("release pressure fsync");
    }
    return NULL;
}

/* Record the actual victim lifetimes on this member before its release.
 * These are observations only; the raw descriptor never writes the member. */
static void record_victim_births(const char *member) {
    const size_t size = 16u << 20;
    unsigned char *media = malloc(size);
    if (!media) fail("allocate victim observation");
    int fd = open(member, O_RDONLY);
    if (fd < 0 || pread(fd, media, size, 0) != (ssize_t)size || close(fd))
        fail("read victim member");
    printf("M2:release-victim-births %s", member);
    for (unsigned group = 0; group < RELEASE_VICTIM_GROUPS; ++group) {
        release_payload_for(0x81000 + RELEASE_PAGES * group);
        const unsigned char *body = memmem(media, size, release_payload, RELEASE_BYTES);
        if (!body || body - media < 96) fail("find exact victim payload");
        const unsigned char *header = body - 96;
        uint64_t birth, len;
        memcpy(&birth, header + 16, sizeof birth);
        memcpy(&len, header + 24, sizeof len);
        if (memcmp(header, "VLOSREC1", 8) || header[15] != 0 || !birth || len != RELEASE_BYTES)
            fail("find exact victim frame");
        printf(" %td:%llu", header - media, (unsigned long long)birth);
    }
    putchar('\n'); fflush(stdout);
    free(media);
}

static int release_cursor(const char *mode) {
    enum { HELD_PAGE = 47, NEW_PAGE = 500 };
    if (!strcmp(mode, "release-snapshot")) {
        int f = open("/saved-file", O_RDONLY);
        if (f < 0) fail("open saved file");
        verify(f, 0, 0);
        return close(f) != 0;
    }
    const char *pressure = getenv("M2_RELEASE_PRESSURE");
    const int retain = pressure && !strcmp(pressure, "retain");
    const unsigned prefill = getenv("M2_RELEASE_MIRROR") ? 95 : RELEASE_PREFILL;
    const int live = !strcmp(mode, "release-live");
    const int resume = !strcmp(mode, "release-resume");
    const int verify_prefix = !live && !resume &&
        ((pressure && !strcmp(pressure, "resume")) || getenv("M2_RELEASE_RECOVERY"));
    const int fill_large = !strcmp(mode, "release-fill-large");
    const int fill_victim = !strcmp(mode, "release-fill");
    int v = open(getenv("M2_MIXED_DISK"), (live || resume || fill_victim || fill_large ? O_RDWR : O_RDONLY) | O_DIRECT);
    if (v < 0) fail("open volume for released-volume test");
    if (fill_large) {
        // Flush distinct non-adjacent blocks. No merging into one payload.
        for (unsigned p = 0; p < 1056; ++p) {
            put(v, 2 * p, 0x7b000 + p);
            barrier(v);
        }
        return close(v) != 0;
    }
    if (fill_victim && pressure) {
        for (unsigned group = 0; group < RELEASE_VICTIM_GROUPS; ++group) {
            if (release_write(v, RELEASE_PAGES * group, 0x81000 + RELEASE_PAGES * group)) {
                fprintf(stderr, "M2:release-victim-refused %u\n", group);
                return 1;
            }
        }
        if (!retain) {
            record_victim_births("/dev/vda");
            if (getenv("M2_RELEASE_MIRROR")) record_victim_births("/dev/vdb");
        }
        puts("M2:release-victim-synced"); fflush(stdout);
        return close(v) != 0;
    }
    if (fill_victim) {
        for (int p = 0; p < 16; ++p) {
            put(v, 64 * p, 0x8100 + p);
            barrier(v);
        }
        return close(v) != 0;
    }
    int f = open("/mnt/data", (live || resume ? O_RDWR : O_RDONLY) | O_DIRECT);
    if (f < 0) fail("hold mounted file");
    if (live && pressure) {
        for (unsigned group = 0; group < RELEASE_SPLIT; ++group)
            if (release_write(v, RELEASE_BASE_PAGE + RELEASE_PAGES * group, 0x92000 + RELEASE_PAGES * group))
                fail("release pressure prefill");
        puts("M2:release-prefill-synced"); fflush(stdout);
    }
    if (live) {
        put(v, HELD_PAGE, 34);
        if (!retain && system("/release-cursor held"))
            fail("destroy victim with outstanding ublk credit");
        barrier(v);
        puts("M2:mixed-release-synced"); fflush(stdout);
    }
    if (live || resume) {
        if (!pressure) {
            if (system("/release-cursor drain")) fail("idle volume-release handoff");
            put(v, NEW_PAGE, 845);
        } else {
            if (live && !retain && system("/release-cursor refill"))
                fail("mounted checkpoint did not activate released space");
            for (unsigned group = RELEASE_SPLIT; group < prefill; ++group) {
                const char *where = release_write(v, RELEASE_BASE_PAGE + RELEASE_PAGES * group, 0x92000 + RELEASE_PAGES * group);
                if (where) {
                    fprintf(stderr, "M2:release-tail-refused at %u (%s)\n", group, where);
                    return 1;
                }
            }
            const char *where = release_write(v, RELEASE_BASE_PAGE + RELEASE_PAGES * prefill, 0xa3000);
            if (retain) {
                if (!where || strcmp(where, "pwrite")) fail("retained victim must refuse new write at admission");
                puts("M2:release-pressure-new ENOSPC"); fflush(stdout);
                for (;;) pause();
            }
            if (where) fail("release pressure new allocation");
            puts("M2:release-pressure-new synced"); fflush(stdout);
        }
        put(f, HELD_PAGE, 14);
        barrier(v);
        barrier(f);
    }
    verify(f, 0, !verify_prefix);
    const unsigned groups = verify_prefix ? RELEASE_SPLIT : prefill + 1;
    for (int p = 0; p < VOLUME_PAGES; ++p) {
        if (pressure && p >= RELEASE_BASE_PAGE && (unsigned)p < RELEASE_BASE_PAGE + RELEASE_PAGES * groups) {
            unsigned delta = p - RELEASE_BASE_PAGE;
            unsigned key = delta < RELEASE_PAGES * prefill ? 0x92000 + delta : 0xa3000 + delta % RELEASE_PAGES;
            fill(key);
            if (pread(v, got, PAGE, (off_t)p * PAGE) != PAGE || memcmp(expected, got, PAGE))
                fail("release pressure exact allocation");
        } else if (p != NEW_PAGE || pressure || verify_prefix) verify_page(v, 1, 1, p);
        else {
            fill(845);
            if (pread(v, got, PAGE, (off_t)p * PAGE) != PAGE || memcmp(expected, got, PAGE))
                fail("new allocation bytes");
        }
    }
    if (live) {
        puts("M2:mixed-release-live-exact"); fflush(stdout);
        for (;;) pause(); /* separate crash while both original descriptors are open */
    }
    return close(v) || close(f);
}

int main(int argc, char **argv) {
    if (argc > 1 && !strncmp(argv[1], "sustained-", strlen("sustained-")))
        return sustained(argc, argv);
    if (argc != 3) return 2;
    if (!strcmp(argv[1], "expect-erofs")) {
        errno = 0;
        int fd = open(argv[2], O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd >= 0 || errno != EROFS) fail("create must fail with EROFS");
        return 0;
    }
    if (!strncmp(argv[1], "release-", sizeof "release-" - 1)) return release_cursor(argv[1]);
    if (!strcmp(argv[1], "pressure-fill")) return mixed_pressure(1, NULL, -1, 0);
    if (!strcmp(argv[1], "pressure-reopen")) return mixed_pressure(0, argv[2], -1, 0);
    if (!strcmp(argv[1], "pressure-hold-fuse")) return mixed_pressure(1, NULL, 0, 0);
    if (!strcmp(argv[1], "pressure-hold-ublk")) return mixed_pressure(1, NULL, 1, 0);
    if (!strcmp(argv[1], "pressure-hold-catalog")) return mixed_pressure(1, NULL, 0, 1);
    if (!strcmp(argv[1], "pressure-hold-filesystem-snapshot")) return mixed_pressure(1, NULL, 1, 1);
    if (!strcmp(argv[1], "pressure-reopen-fuse")) return mixed_pressure(0, argv[2], 0, 0);
    if (!strcmp(argv[1], "pressure-reopen-ublk")) return mixed_pressure(0, argv[2], 1, 0);
    const int standalone_seed = !strcmp(argv[1], "standalone-seed");
    if (standalone_seed || !strcmp(argv[1], "standalone-selected")) {
        if (strcmp(argv[2], "volume-first")) return 2;
        const char *path = getenv("M2_MIXED_DISK");
        if (!path) return 2;
        int fd = open(path, O_RDONLY | O_DIRECT | O_NOFOLLOW);
        if (fd < 0) fail("open recovered standalone volume");
        uint64_t len = 0;
        if (ioctl(fd, BLKGETSIZE64, &len) || len != (uint64_t)VOLUME_PAGES * PAGE)
            fail("recovered standalone volume geometry");
        verify(fd, 1, standalone_seed ? 0 : 2);
        if (close(fd)) fail("close recovered standalone volume");
        puts(standalone_seed ? "M2:standalone-seed-exact" : "M2:standalone-valid-target-exact");
        return 0;
    }
    const int span_seed = !strcmp(argv[1], "span-seed");
    if (span_seed || !strcmp(argv[1], "span-verify")) {
        const char *path = getenv("M2_MIXED_DISK");
        int fd = open(path, (span_seed ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
        if (fd < 0) fail("open fragmented named volume");
        span_range(fd, span_seed);
        if (close(fd)) fail("close fragmented volume consumer");
        return 0;
    }
    if (!strcmp(argv[1], "old-disk")) {
        int flags = fcntl(9, F_GETFL);
        if (flags < 0 || fcntl(9, F_SETFL, flags | O_DIRECT)) fail("bypass old disk page cache");
        errno = 0;
        ssize_t n = pread(9, got, PAGE, 3 * PAGE);
        const int error = errno;
        if (n == -1 && error == EIO) return 0;
        // If Linux removed the gendisk before the read, its retained fd
        // can report EOF. Require that the old fd now has zero capacity.
        uint64_t size = UINT64_MAX;
        if (n == 0 && !ioctl(9, BLKGETSIZE64, &size) && size == 0) return 0;
        fprintf(stderr, "old disk read: result=%zd errno=%d capacity=%llu\n",
                n, error, (unsigned long long)size);
        return 1;
    }
    if (!strcmp(argv[1], "clean-ublk-clean") || !strcmp(argv[1], "clean-ublk-fault")) {
        const int fault = !strcmp(argv[1], "clean-ublk-fault");
        int flags = fcntl(9, F_GETFL);
        if (flags < 0 || fcntl(9, F_SETFL, flags | O_DIRECT)) fail("use held block descriptor directly");
        verify_page(9, 1, 0, 3);
        verify_page(9, 1, 0, 47);
        if (fault) {
            int arm = open("/fail-clean-ublk-sync", O_CREAT | O_EXCL | O_WRONLY, 0600);
            if (arm < 0 || close(arm)) fail("arm clean volume flush fault");
            if (fsync(9) != -1 || errno != EIO || !access("/fail-clean-ublk-sync", F_OK))
                fail("expected exact clean flush EIO");
            puts("M2:clean-ublk-original-eio");
        } else {
            barrier(9);
            puts("M2:clean-ublk-first-acked");
        }
        int flushed = fsync(9), flush_error = errno;
        fill(34);
        ssize_t written = pwrite(9, expected, PAGE, 47 * PAGE);
        int write_error = errno;
        if (written == PAGE && !fsync(9)) {
            verify_page(9, 1, 1, 47);
            puts("M2:clean-ublk-followup-acked");
            return fault || flushed != 0;
        }
        if (!fault || flushed != -1 || flush_error != EIO || written != -1 || write_error != EIO) {
            fprintf(stderr, "held block flush=%d errno=%d write=%zd errno=%d\n",
                    flushed, flush_error, written, write_error);
            return 1;
        }
        verify_page(9, 1, 0, 3);
        verify_page(9, 1, 0, 47);
        puts("M2:clean-ublk-followup-refused");
        return 0;
    }
    if (!strcmp(argv[1], "root-close-failed")) {
        int flags = fcntl(9, F_GETFL);
        if (flags < 0 || fcntl(9, F_SETFL, flags | O_DIRECT)) fail("use held block descriptor directly");
        verify_page(9, 1, 0, 3);
        int flush = fsync(9);
        int flush_error = errno;
        fill(34);
        ssize_t written = pwrite(9, expected, PAGE, 47 * PAGE);
        int write_error = errno;
        if (written == PAGE && fsync(9) == 0) {
            puts("M2:root-close-sibling-acked");
            return 1;
        }
        if (flush != -1 || flush_error != EIO || written != -1 || write_error != EIO) {
            fprintf(stderr, "held block flush=%d errno=%d write=%zd errno=%d\n",
                    flush, flush_error, written, write_error);
            return 1;
        }
        verify_page(9, 1, 0, 47);
        puts("M2:root-close-sibling-refused");
        return 0;
    }
    if (!strcmp(argv[1], "shutdown-held")) {
        int flags = fcntl(9, F_GETFL);
        if (flags < 0 || fcntl(9, F_SETFL, flags | O_DIRECT)) fail("use held block descriptor directly");
        verify_page(9, 1, 0, 47);
        put(9, 47, 34);
        barrier(9);
        // Sample both independent guards and a hole on the original
        // descriptor. The cold run verifies the whole volume.
        verify_page(9, 1, 1, 3);
        verify_page(9, 1, 1, 47);
        verify_page(9, 1, 1, 257);
        verify_page(9, 1, 1, 258);
        puts("M2:mixed-owner-held-descriptor-synced");
        return 0;
    }
    const int busy = !strcmp(argv[1], "busy-seed");
    const int held = !strcmp(argv[1], "advance-held");
    const int seed = busy || !strcmp(argv[1], "seed");
    const int advance = held || !strcmp(argv[1], "advance");
    const int interrupt = !strcmp(argv[1], "interrupt");
    const int verify_seed = !strcmp(argv[1], "verify-seed");
    const int verify_shutdown = !strcmp(argv[1], "verify-shutdown");
    const int selected = !strcmp(argv[1], "selected");
    if (!seed && !advance && !interrupt && !verify_seed && !selected && !verify_shutdown && strcmp(argv[1], "final")) return 2;
    const int volume_first = !strcmp(argv[2], "volume-first");
    if (!volume_first && strcmp(argv[2], "file-first")) return 2;
    const int mode = (seed || advance || interrupt || selected ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW;
    int f = open("/mnt/data", mode | (seed ? O_CREAT|O_EXCL : 0), 0600);
    if (f < 0) fail("open mounted file");
    const char *disk = getenv("M2_MIXED_DISK");
    int v = held ? 9 : open(disk ? disk : "/dev/ublkb0", mode);
    if (v < 0) fail("open named volume");
    if (held) {
        int flags = fcntl(v, F_GETFL);
        if (flags < 0 || fcntl(v, F_SETFL, flags | O_DIRECT)) fail("use held block descriptor directly");
    }
    uint64_t len = 0; struct stat st;
    if (ioctl(v, BLKGETSIZE64, &len) || len != (uint64_t)VOLUME_PAGES*PAGE) fail("volume geometry");
    if (seed) {
        put(f, 0, 11); put(f, FILE_PAGES-1, 12); put(v, 3, 31); put(v, 257, 32);
        barrier(volume_first ? v : f); barrier(volume_first ? f : v);
        int dir = open("/mnt", O_RDONLY|O_DIRECTORY); if (dir < 0) fail("open mounted directory");
        barrier(dir); if (close(dir)) fail("close directory");
        if (busy) goto close_consumers;
        puts("M2:mixed-file-volume-acked"); fflush(stdout);
        for (;;) pause(); /* no close, export, or unmount before the cut */
    }
    const int prefix_gate = !access("/ordinary-ublk-prefix", F_OK);
    // These boots follow a cut taken only after the warm write completed.
    prefix_warmed = prefix_gate && !interrupt;
    if (fstat(f, &st) || st.st_size != FILE_PAGES*PAGE) fail("file geometry");
    if (selected) {
        verify(f, 0, volume_first ? 0 : 2);
        verify(v, 1, volume_first ? 2 : 0);
    } else if (verify_shutdown) {
        verify(f, 0, 0);
        verify(v, 1, 1);
    } else {
        verify(f,0,!advance && !interrupt && !verify_seed); verify(v,1,!advance && !interrupt && !verify_seed);
    }
    if (interrupt) {
        if (prefix_gate) {
            // Cold import burns the remainder of the prior owner's receipt
            // reservation. Let this owner reserve a fresh range before the
            // shared-prepare cut, on the very same volume descriptor.
            put(v, 3, 1337);
            barrier(v);
            prefix_warmed = 1;
            verify_page(v, 1, 0, 3);
            puts("M2:ublk-shared-prefix-warm-acked");
            fflush(stdout);
        }
        int fd = volume_first ? v : f;
        put(fd, 47, volume_first ? 83 : 81);
        int arm = open("/arm", O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (arm < 0 || close(arm)) fail("arm checkpoint cut");
        puts("M2:mixed-sync-issued"); fflush(stdout);
        barrier(fd);
        puts("M2:mixed-unexpected-ack"); return 1;
    }
    if (advance || selected) {
        put(f,47,14); put(v,47,34); barrier(volume_first ? f : v); barrier(volume_first ? v : f);
        puts("M2:mixed-recovered-and-advanced");
    } else puts("M2:mixed-successor-exact");
close_consumers:
    if (close(v) || close(f)) fail("close consumer");
    return 0;
}
