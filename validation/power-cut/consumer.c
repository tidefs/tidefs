/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <poll.h>
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define RAW_CHOICE_BYTES 216

#define FRAME 4096
static const char old[] = "target bytes before replacement";
static const char new[] = "M2 acknowledged replacement e71f3e8b: exact bytes";

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "%s:%d: %s: %s\n", \
    __FILE__, __LINE__, #expr, strerror(errno)); exit(1); } } while (0)

static void content(int fd, const char *want)
{
    char data[128];
    CHECK(fd >= 0);
    CHECK(pread(fd, data, sizeof(data), 0) == (ssize_t)strlen(want));
    CHECK(memcmp(data, want, strlen(want)) == 0);
}

static void create(int dir, const char *name, const char *bytes)
{
    int fd = openat(dir, name, O_CREAT|O_EXCL|O_RDWR, 0600);
    CHECK(fd >= 0);
    CHECK(write(fd, bytes, strlen(bytes)) == (ssize_t)strlen(bytes));
    CHECK(fsync(fd) == 0);
    CHECK(close(fd) == 0);
}

static void file_case(const char *point, int write_mode)
{
    int dir = open(point, O_RDONLY|O_DIRECTORY);
    struct stat dest;
    struct stat prior;
    CHECK(dir >= 0);
    if (write_mode) {
        create(dir, "live", old);
        int stale = openat(dir, "live", O_RDONLY);
        CHECK(stale >= 0 && fstat(stale, &prior) == 0);
        create(dir, "staged", new);
        CHECK(renameat(dir, "staged", dir, "live") == 0);
        CHECK(fsync(dir) == 0);
        CHECK(fstatat(dir, "live", &dest, 0) == 0 && prior.st_ino != dest.st_ino);
        CHECK(fstat(stale, &dest) == 0 && dest.st_nlink == 0);
        content(stale, old);
        CHECK(close(stale) == 0);
    }
    CHECK(fstatat(dir, "staged", &dest, 0) == -1 && errno == ENOENT);
    int fd = openat(dir, "live", O_RDONLY);
    content(fd, new);
    CHECK(close(fd) == 0);
    CHECK(close(dir) == 0);
}

static void ordinary_file_case(const char *point, const char *phase)
{
    static const char original[] = "first durable file contents";
    static const char replacement[] = "not yet a durable overwrite";
    static const char guard[] = "independently durable guard";
    static const char next[] = "write after recovery";
    int dir = open(point, O_RDONLY|O_DIRECTORY);
    CHECK(dir >= 0);
    if (strcmp(phase, "fuse-seed") == 0) {
        create(dir, "live", original);
        create(dir, "guard", guard);
        CHECK(fsync(dir) == 0);
    } else if (strcmp(phase, "fuse-fenced") == 0) {
        int fd = openat(dir, "live", O_RDONLY);
        content(fd, original);
        // FUSE close can invoke the fenced flush path even on a read handle.
        CHECK(close(fd) == 0 || errno == EIO);
        fd = openat(dir, "guard", O_RDONLY);
        content(fd, guard);
        CHECK(close(fd) == 0 || errno == EIO);
        errno = 0;
        fd = openat(dir, "must-not-create", O_CREAT | O_EXCL | O_WRONLY, 0600);
        CHECK(fd == -1 && errno == EIO);
    } else {
        int cut = strcmp(phase, "fuse-cut") == 0;
        int successor = strcmp(phase, "fuse-receipt-successor") == 0;
        int fd = openat(dir, "live", cut ? O_RDWR : O_RDONLY);
        content(fd, successor ? replacement : original);
        if (cut) {
            CHECK(pwrite(fd, replacement, sizeof(replacement)-1, 0) == sizeof(replacement)-1);
            CHECK(fsync(fd) == 0);
            CHECK(lseek(fd, 0, SEEK_SET) == 0);
            content(fd, replacement);
        }
        CHECK(close(fd) == 0);
        fd = openat(dir, "guard", O_RDONLY);
        content(fd, guard);
        CHECK(close(fd) == 0);
        if (strcmp(phase, "fuse-verify") == 0) {
            create(dir, "after", next);
            CHECK(fsync(dir) == 0);
        } else if (strcmp(phase, "fuse-reopen") == 0) {
            fd = openat(dir, "after", O_RDONLY);
            content(fd, next);
            CHECK(close(fd) == 0);
        } else {
            CHECK(cut || successor || strcmp(phase, "fuse-first-readonly") == 0);
        }
    }
    CHECK(close(dir) == 0);
}

static const char volume_marker[] = "M2 acknowledged volume c10e92b7: exact bytes";
#define VOLUME_MARKER_OFFSET 128
static void block_pattern(char expected[2*FRAME])
{
    for (size_t i = 0; i < 2*FRAME; ++i)
        expected[i] = (char)((i*13+i/FRAME)%239);
    memcpy(expected + VOLUME_MARKER_OFFSET, volume_marker, sizeof(volume_marker));
}

static void block_case(const char *dev, const char *stats, int write_mode)
{
    _Alignas(FRAME) char expected[2*FRAME], data[2*FRAME];
    int fd = open(dev, (write_mode ? O_RDWR : O_RDONLY)|O_DIRECT);
    struct stat mode;
    CHECK(fd >= 0 && fstat(fd, &mode) == 0 && S_ISBLK(mode.st_mode));
    block_pattern(expected);
    if (write_mode) {
        unsigned long long before = 0, after = 0;
        FILE *in = fopen(stats, "r");
        CHECK(in != NULL);
        for (int i = 0; i < 16; ++i)
            CHECK(fscanf(in, "%llu", &before) == 1);
        CHECK(fclose(in) == 0);
        CHECK(pwrite(fd, expected, sizeof(expected), 3*FRAME) == sizeof(expected));
        CHECK(fsync(fd) == 0);
        in = fopen(stats, "r");
        CHECK(in != NULL);
        for (int i = 0; i < 16; ++i)
            CHECK(fscanf(in, "%llu", &after) == 1);
        CHECK(after > before && fclose(in) == 0);
    }
    CHECK(pread(fd, data, sizeof(data), 3*FRAME) == sizeof(data));
    CHECK(memcmp(data, expected, sizeof(data)) == 0);
    CHECK(pread(fd, data, FRAME, 0) == FRAME);
    CHECK(memcmp(data, (char[FRAME]){0}, FRAME) == 0);
    CHECK(close(fd) == 0);
}

static long long corrupt(const char *member, const char *marker, size_t len)
{
    char page[FRAME];
    int fd = open(member, O_RDWR|O_NOFOLLOW);
    off_t match = -1;
    struct stat st;
    CHECK(fd >= 0 && fstat(fd, &st) == 0 && S_ISREG(st.st_mode));
    for (off_t pos = 1<<20; pos < st.st_size-(1<<20); pos += FRAME) {
        CHECK(pread(fd, page, FRAME, pos) == FRAME);
        char *hit = memmem(page, FRAME, marker, len);
        if (hit != NULL) {
            CHECK(match == -1);
            size_t next = (size_t)(hit - page) + 1;
            CHECK(memmem(page + next, FRAME - next, marker, len) == NULL);
            match = pos + (hit-page);
        }
    }
    CHECK(match >= 0);
    char damaged = marker[0] ^ 1, readback;
    CHECK(pwrite(fd, &damaged, 1, match) == 1 && fsync(fd) == 0);
    CHECK(pread(fd, &readback, 1, match) == 1 && readback == damaged);
    CHECK(close(fd) == 0);
    return (long long)match;
}

static void deny_corruption(const char *point, const char *member)
{
    int dir = open(point, O_RDONLY|O_DIRECTORY);
    CHECK(dir >= 0);
    int fd = openat(dir, "live", O_RDONLY);
    content(fd, new);
    /* The fixture mutates its own private image out of band after admission. */
    printf("M2:corrupted-byte=%lld\n", corrupt(member, new, sizeof(new)-1));
    char byte = 0;
    CHECK(pread(fd, &byte, 1, 0) == -1 && errno == EIO && byte == 0);
    CHECK(close(fd) == 0 && close(dir) == 0);
    puts("M2:corrupt-read-eio");
}

static void deny_volume_corruption(const char *dev, const char *member)
{
    char expected[2*FRAME];
    _Alignas(FRAME) char data[FRAME];
    struct stat mode;
    int fd = open(dev, O_RDONLY|O_DIRECT);
    CHECK(fd >= 0 && fstat(fd, &mode) == 0 && S_ISBLK(mode.st_mode));
    block_pattern(expected);
    CHECK(pread(fd, data, FRAME, 3*FRAME) == FRAME);
    CHECK(memcmp(data, expected, FRAME) == 0);
    printf("M2:volume-corrupted-byte=%lld\n",
           corrupt(member, volume_marker, sizeof(volume_marker)-1));
    memset(data, 0x5a, sizeof(data));
    CHECK(pread(fd, data, FRAME, 3*FRAME) == -1 && errno == EIO);
    for (size_t i = 0; i < sizeof(data); ++i)
        CHECK(data[i] == 0x5a);
    CHECK(close(fd) == 0);
    puts("M2:volume-corrupt-read-eio");
}

/* Hold a real carrier descriptor before telling init to pause the owner.
 * Start one operation only after the parent releases the local FIFO. */
static void owner_loss(const char *target, int block, int retired)
{
    int fd = open(target, O_RDWR | (block ? O_DIRECT : 0));
    CHECK(fd >= 0);
    int ready = open("/owner-client-ready", O_CREAT | O_EXCL | O_WRONLY, 0600);
    CHECK(ready >= 0 && close(ready) == 0);
    int go = open("/owner-client-go", O_RDONLY);
    char byte;
    CHECK(go >= 0 && read(go, &byte, 1) == 1 && close(go) == 0);
    _Alignas(FRAME) char data[FRAME];
    memset(data, 0x5a, sizeof(data));
    errno = 0;
    ssize_t result = block ? pwrite(fd, data, sizeof(data), 0) : fsync(fd);
    int error = errno;
    printf("M2:owner-loss-client %s result=%zd errno=%d\n", block ? "ublk" : "fuse", result, error);
    // Linux may report ENOSPC after retiring the old disk at zero capacity.
    CHECK(result == -1 && (error == EIO || (retired && error == ENOSPC) ||
          (!block && (error == ECONNABORTED || error == ENOTCONN))));
    if (retired) puts("M2:ublk-retired-descriptor-refused");
    /* close need not report the same error again. */
    (void)close(fd);
}

static void fence_pages(int fd, unsigned char first)
{
    _Alignas(FRAME) unsigned char page[FRAME];
    CHECK(pread(fd, page, FRAME, 0) == FRAME);
    for (size_t i = 0; i < sizeof(page); ++i) CHECK(page[i] == first);
    CHECK(pread(fd, page, FRAME, 8 * FRAME) == FRAME);
    for (size_t i = 0; i < sizeof(page); ++i) CHECK(page[i] == 0x67);
}

static void map_page(int fd, off_t offset, unsigned char byte, int write)
{
    _Alignas(FRAME) unsigned char page[FRAME];
    if (write) {
        memset(page, byte, FRAME);
        CHECK(pwrite(fd, page, FRAME, offset) == FRAME);
    } else {
        CHECK(pread(fd, page, FRAME, offset) == FRAME);
        for (size_t i = 0; i < FRAME; ++i) CHECK(page[i] == byte);
    }
}

static int span_generation(int raw, uint64_t *generation)
{
    unsigned char first[88], second[88];
    if (pread(raw, first, sizeof first, 274432) != sizeof first ||
        pread(raw, second, sizeof second, 278528) != sizeof second ||
        memcmp(first, "TFRAWSEL", 8) || memcmp(first, second, sizeof first))
        return 0;
    uint64_t raw_generation;
    memcpy(&raw_generation, first + 8, sizeof raw_generation);
    *generation = le64toh(raw_generation);
    return *generation != 0;
}

static void wait_for_inventory_retry(int raw, uint64_t before)
{
    uint64_t after = 0;
    for (unsigned wait = 0; wait < 300; ++wait) {
        if (span_generation(raw, &after) && after > before) break;
        usleep(10000);
    }
    if (after <= before) {
        puts("M2:ublk-idle-retirement-no-retry");
        exit(1);
    }
    printf("M2:ublk-idle-retirement-retried before=%llu after=%llu\n",
           (unsigned long long)before, (unsigned long long)after);
}

static void verify_idle_checkpoint_retry(int raw, int omission)
{
    unsigned long long before, birth, omitted;
    FILE *observed = fopen(omission ? "/checkpoint-omission-observed" :
                                      "/checkpoint-predecessor-observed", "r");
    CHECK(observed && fscanf(observed, "%llu %llu", &before, &birth) == 2);
    if (omission) CHECK(fscanf(observed, "%llu", &omitted) == 1 && omitted > 0);
    CHECK(fclose(observed) == 0 && birth > 0);
    wait_for_inventory_retry(raw, before);
    unsigned char first[RAW_CHOICE_BYTES], second[RAW_CHOICE_BYTES];
    uint64_t selected;
    CHECK(pread(raw, first, sizeof first, 282624) == sizeof first);
    CHECK(pread(raw, second, sizeof second, 286720) == sizeof second);
    memcpy(&selected, first + 8, sizeof selected);
    CHECK(!memcmp(first, second, sizeof first) && le64toh(selected) == birth);
    printf("M2:ublk-idle-checkpoint-unchanged-receipt birth=%llu\n", birth);
    if (omission) {
        /* Tip-only absence is sound for this unheld full inventory
         * fixture, not for a delta that inherits rows from its parent. */
        unsigned char span[88], mate[88], descriptor[144];
        uint64_t tip, length, generation;
        CHECK(pread(raw, span, sizeof span, 274432) == sizeof span);
        CHECK(pread(raw, mate, sizeof mate, 278528) == sizeof mate);
        CHECK(!memcmp(span, "TFRAWSEL", 8) && !memcmp(span, mate, sizeof span));
        memcpy(&generation, span + 8, sizeof generation);
        CHECK(le64toh(generation) > before);
        memcpy(&tip, span + 16, sizeof tip);
        tip = le64toh(tip);
        CHECK(tip >= 294912 && tip % FRAME == 0 && tip <= INT64_MAX - FRAME - (16 << 20));
        CHECK(pread(raw, descriptor, sizeof descriptor, tip) == sizeof descriptor);
        CHECK(!memcmp(descriptor, "TFRAWDES", 8) && !memcmp(descriptor + 8, span + 8, 8) &&
              !memcmp(descriptor + 112, span + 24, 32));
        memcpy(&length, descriptor + 72, sizeof length);
        length = le64toh(length);
        enum { INVENTORY_HEADER = 17, KEY_BYTES = 32, BIRTH_BYTES = 8, CHECKSUM_BYTES = 8 };
        CHECK(!(length & (UINT64_C(1) << 63))); // selected delta is not a full base
        CHECK(length >= INVENTORY_HEADER && length < (16 << 20));
        unsigned char *inventory = malloc(length);
        CHECK(inventory && pread(raw, inventory, length, tip + FRAME) == (ssize_t)length);
        uint64_t witnesses;
        memcpy(&witnesses, inventory + 8, sizeof witnesses);
        CHECK(le64toh(witnesses) == 0); // singleton has no mirror omissions
        unsigned int address_bytes = inventory[16];
        CHECK(!(address_bytes & 0x80) && address_bytes >= 1 && address_bytes <= 8); // no held-workspace tail
        unsigned int birth_offset = KEY_BYTES + 2 * address_bytes;
        unsigned int row_bytes = birth_offset + BIRTH_BYTES + CHECKSUM_BYTES + 1;
        CHECK((length - INVENTORY_HEADER) % row_bytes == 0);
        for (uint64_t at = INVENTORY_HEADER; at < length; at += row_bytes) {
            uint64_t sequence;
            memcpy(&sequence, inventory + at + birth_offset, sizeof sequence);
            CHECK(le64toh(sequence) != omitted);
        }
        free(inventory);
        printf("M2:ublk-idle-checkpoint-omission-retired birth=%llu\n", omitted);
    }
}

/* Keep the same direct descriptor open from the first overwrite through the
 * host crash marker. Use distinct nonzero pages so reuse can't pass on holes. */
static void volume_reuse(const char *phase, const char *path, const char *member)
{
    enum { PAGES = 32, RUN = 4096, NEW_AT = 3072 };
    const off_t base = 1 << 20, fresh = 2 << 20, guard = 4 << 20;
    int clean = !strcmp(phase, "volume-reuse-checkpoint");
    int full = !strcmp(phase, "volume-reuse-checkpoint-verify");
    int seed = !strcmp(phase, "volume-reuse-seed");
    int cut = !strcmp(phase, "volume-reuse-mirror-cut");
    int resume = !strcmp(phase, "volume-reuse-mirror-resume");
    int mirror_churn = cut || resume || !strcmp(phase, "volume-reuse-mirror-churn");
    int partial = !strcmp(phase, "volume-reuse-mirror-verify");
    int churn = clean || mirror_churn || !strcmp(phase, "volume-reuse-churn");
    int predecessor_retry = !strcmp(phase, "volume-reuse-retry-predecessor");
    int omission_retry = !strcmp(phase, "volume-reuse-retry-omission");
    int retry = omission_retry || predecessor_retry || !strcmp(phase, "volume-reuse-retry");
    int snapshot = !strcmp(phase, "volume-reuse-snapshot");
    churn |= retry;
    CHECK(seed || churn || snapshot || partial || full || !strcmp(phase, "volume-reuse-verify"));
    unsigned completed = RUN, first = 1;
    if (partial || resume) {
        char *end;
        CHECK(member && *member);
        unsigned long parsed = strtoul(member, &end, 10);
        CHECK(!*end && parsed <= RUN);
        if (resume) first = (unsigned)parsed + 1;
        else completed = (unsigned)parsed;
    }
    int fd = open(path, (seed || churn ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    if (seed) {
        map_page(fd, guard, 119, 1);
        CHECK(fdatasync(fd) == 0);
        CHECK(close(fd) == 0);
        return;
    }
    CHECK(partial || resume || retry == (member != NULL));
    int raw = retry ? open(member, O_RDONLY | O_NOFOLLOW) : -1;
    CHECK(!retry || raw >= 0);
    int injected = 0;
    if (predecessor_retry || omission_retry) {
        const char *fault = omission_retry ? "/fail-idle-checkpoint-omission-once" :
                                             "/fail-idle-checkpoint-predecessor-once";
        int arm = open(fault, O_WRONLY | O_CREAT | O_EXCL, 0600);
        CHECK(arm >= 0 && close(arm) == 0);
    }
    _Alignas(FRAME) unsigned char page[FRAME];
    for (unsigned write = first; churn && write <= RUN; ++write) {
        uint64_t state = UINT64_C(0xbde3b9dd83575141) + write;
        for (size_t i = 0; i < FRAME; ++i) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            page[i] = (unsigned char)state;
        }
        if (cut) {
            int mark = open("/mirror-inventory-cut-request", O_WRONLY | O_CREAT | O_TRUNC, 0600);
            CHECK(mark >= 0 && dprintf(mark, "%u\n", write - 1) > 0 && close(mark) == 0);
            mark = open("/mirror-inventory-cut-armed", O_WRONLY | O_CREAT | O_EXCL, 0600);
            CHECK(mark >= 0 && close(mark) == 0);
        }
        ssize_t written = pwrite(fd, page, FRAME, base + ((write - 1) % PAGES) * FRAME);
        int write_errno = errno;
        if (cut) CHECK(unlink("/mirror-inventory-cut-armed") == 0);
        if ((predecessor_retry || omission_retry) && !injected &&
            !access(omission_retry ? "/checkpoint-omission-observed" :
                                       "/checkpoint-predecessor-observed", F_OK)) {
            // No further user I/O until the idle worker advances the raw
            // selection. The selecting Pool receipt must remain unchanged.
            verify_idle_checkpoint_retry(raw, omission_retry);
            injected = 1;
            if (written == -1) {
                // The armed write may discover the injected read failure
                // before credit is granted. Retry only that marked request.
                CHECK(write_errno == EIO || write_errno == EINVAL);
                --write;
                continue;
            }
        }
        if (mirror_churn && written == -1 && write_errno == ENOSPC) {
            printf("M2:mirror-reuse-result %u enospc\n", write - 1);
            CHECK(fflush(stdout) == 0);
            for (;;) pause();
        }
        if (written != FRAME || fdatasync(fd)) {
            fprintf(stderr, "overwrite %u: %s\n", write, strerror(errno));
            exit(1);
        }
        if (retry && !predecessor_retry && !omission_retry && !injected &&
            write >= 512 && write < NEW_AT) {
            uint64_t before = 0;
            CHECK(span_generation(raw, &before));
            const char *fault = "/fail-idle-retirement-read-once";
            int arm = open(fault, O_WRONLY | O_CREAT | O_EXCL, 0600);
            CHECK(arm >= 0 && close(arm) == 0);
            for (unsigned wait = 0; wait < 8 && !access(fault, F_OK); ++wait)
                usleep(10000);
            if (access(fault, F_OK)) {
                CHECK(errno == ENOENT);
                injected = 1;
                wait_for_inventory_retry(raw, before);
            } else {
                CHECK(unlink(fault) == 0);
            }
        }
        if (write == NEW_AT) {
            map_page(fd, fresh, 0, 0);
            map_page(fd, fresh, 193, 1);
            CHECK(fdatasync(fd) == 0);
            puts("M2:standalone-reuse-new-block");
        }
    }
    for (unsigned n = 0; n < PAGES; ++n) {
        CHECK(pread(fd, page, FRAME, base + n * FRAME) == FRAME);
        unsigned birth = n + 1;
        if (birth <= completed) birth += (completed - birth) / PAGES * PAGES;
        uint64_t state = UINT64_C(0xbde3b9dd83575141) + birth;
        for (size_t i = 0; i < FRAME; ++i) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            CHECK(page[i] == (snapshot || birth > completed ? 0 : (unsigned char)state));
        }
    }
    map_page(fd, guard, 119, 0);
    map_page(fd, fresh, snapshot || completed < NEW_AT ? 0 : 193, 0);
    if (clean || full) {
        // The pattern loop above checked all overwritten pages. Check
        // both standalone guards and every other page in the 8 MiB disk.
        for (off_t pos = 0; pos < (8 << 20); pos += FRAME) {
            if ((pos >= base && pos < base + PAGES * FRAME) || pos == guard || pos == fresh)
                continue;
            map_page(fd, pos, 0, 0);
        }
        puts("M2:checkpoint-volume-2048-exact");
    }
    CHECK(!retry || injected);
    if (raw >= 0) CHECK(close(raw) == 0);
    if (churn) {
        puts("M2:standalone-reuse-4096-exact");
        if (mirror_churn) printf("M2:mirror-reuse-result %u exact\n", RUN);
        CHECK(fflush(stdout) == 0);
        if (!clean) for (;;) pause();
    }
    CHECK(close(fd) == 0);
}

static void volume_map(const char *phase, const char *path)
{
    const off_t boundary = 256L * 1024 * 1024;
    int fd = open(path, O_RDWR | O_DIRECT);
    CHECK(fd >= 0);
    if (!strcmp(phase, "volume-map-seed")) {
        map_page(fd, 0, 0x17, 1);
        CHECK(fsync(fd) == 0);
    } else if (!strcmp(phase, "volume-map-grow")) {
        map_page(fd, 0, 0x17, 0);
        map_page(fd, boundary, 0, 0);
        map_page(fd, boundary - FRAME, 0x28, 1);
        map_page(fd, boundary, 0x39, 1);
        CHECK(fsync(fd) == 0);
    } else if (!strcmp(phase, "volume-map-zeroout-tail")) {
        uint64_t range[] = {boundary - FRAME, 3 * FRAME};
        CHECK(ioctl(fd, BLKZEROOUT, range) == 0);
        CHECK(fdatasync(fd) == 0);
        map_page(fd, boundary + FRAME, 0, 0);
        map_page(fd, boundary, 0, 0);
        map_page(fd, boundary - FRAME, 0, 0);
        map_page(fd, 0, 0x17, 0);
    } else if (!strcmp(phase, "volume-map-discard-tail")) {
        uint64_t discard[] = {boundary - FRAME, 2 * FRAME};
        CHECK(ioctl(fd, BLKDISCARD, discard) == 0);
        CHECK(fsync(fd) == 0);
    } else {
        map_page(fd, 0, 0x17, 0);
        map_page(fd, boundary - FRAME, !strcmp(phase, "volume-map-exact") ? 0x28 : 0, 0);
        map_page(fd, boundary, !strcmp(phase, "volume-map-exact") ? 0x39 : 0, 0);
    }
    CHECK(close(fd) == 0);
}

static void volume_sibling(const char *operation, const char *path, const char *value)
{
    int write = !strcmp(operation, "volume-sibling-write");
    CHECK(write || !strcmp(operation, "volume-sibling-check"));
    CHECK(strlen(value) == 1);
    int fd = open(path, (write ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    map_page(fd, 0, (unsigned char)value[0], write);
    map_page(fd, 8 * FRAME, (unsigned char)(value[0] + 1), write);
    if (write) CHECK(fsync(fd) == 0);
    CHECK(close(fd) == 0);
}

// Keep the original descriptor open until the host cuts the whole guest.
// This consumer must not issue its own flush or close to make the write durable.
static void volume_dsync(const char *path, int fail)
{
    int fd = open(path, O_RDWR | O_DIRECT | O_DSYNC | O_NOFOLLOW);
    CHECK(fd >= 0);
    _Alignas(FRAME) unsigned char page[FRAME];
    memset(page, 'M', sizeof page);
    ssize_t rc = pwrite(fd, page, sizeof page, 0);
    if (fail) {
        CHECK(rc == -1 && errno == EIO);
        puts("M2:ublk-dsync-write-eio");
    } else {
        CHECK(rc == sizeof page);
        puts("M2:ublk-dsync-write-acked");
    }
    CHECK(fflush(stdout) == 0);
    for (;;) pause();
}

static void volume_check_sparse(const char *path, unsigned char data, unsigned char guard)
{
    int fd = open(path, O_RDONLY | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    for (off_t block = 0; block < 8388608 / FRAME; block++)
        map_page(fd, block * FRAME, block == 0 ? data : block == 8 ? guard : 0, 0);
    CHECK(close(fd) == 0);
}

// Lose the current mate while the owner is live. Neither a clean barrier
// nor a dirty publication may overwrite the surviving choice or repair the
// erased copy behind the owner's back.
static void volume_receipt_peer(const char *path, unsigned char choices[3][RAW_CHOICE_BYTES], int verify)
{
    int fd = open(path, O_RDONLY | O_NOFOLLOW);
    unsigned char observed[RAW_CHOICE_BYTES], zero[RAW_CHOICE_BYTES] = {0};
    CHECK(fd >= 0);
    for (off_t slot = 0; slot < 3; slot++) {
        CHECK(pread(fd, observed, sizeof observed, 282624 + slot * 4096) == sizeof observed);
        if (verify) {
            CHECK(memcmp(choices[slot], observed, sizeof observed) == 0);
        } else {
            memcpy(choices[slot], observed, sizeof observed);
            CHECK(memcmp(choices[0], observed, sizeof observed) == 0);
        }
    }
    CHECK(memcmp(choices[0], zero, 8) != 0 && memcmp(choices[0] + 8, zero, 8) != 0);
    CHECK(close(fd) == 0);
}

static pid_t group_sync_actor(int fd, int replies)
{
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        CHECK(write(replies, "i", 1) == 1);
        CHECK(fsync(fd) == 0);
        CHECK(write(replies, "s", 1) == 1);
        _exit(0);
    }
    return child;
}

static void volume_group(const char *const paths[3], int cut, const char *peer)
{
    const unsigned char seed[3] = {'A', 'K', 'U'};
    const unsigned char edit[3] = {'E', 'O', 0};
    int fd[3];
    for (size_t i = 0; i < 3; i++) {
        fd[i] = open(paths[i], (cut ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
        CHECK(fd[i] >= 0);
        uint64_t capacity;
        CHECK(ioctl(fd[i], BLKGETSIZE64, &capacity) == 0 && capacity == 8388608);
        for (off_t block = 0; block < 8388608 / FRAME; block++) {
            unsigned char want = block == 0 ? seed[i] : block == 8 ? seed[i] + 1 :
                block == 2 && !cut ? edit[i] : 0;
            map_page(fd[i], block * FRAME, want, 0);
        }
        if (!cut) CHECK(close(fd[i]) == 0);
    }
    if (!cut) return;

    map_page(fd[0], 2 * FRAME, edit[0], 1);
    map_page(fd[1], 2 * FRAME, edit[1], 1);
    const char *members[] = {"/dev/vda", peer};
    for (size_t i = 0; i < (peer ? 2 : 1); ++i) {
        unsigned char choices[3][RAW_CHOICE_BYTES];
        volume_receipt_peer(members[i], choices, 0);
        uint64_t generation;
        memcpy(&generation, choices[0], sizeof generation);
        printf("M2:group-pair-predecessor-%zu %llu\n", i, (unsigned long long)le64toh(generation));
    }
    CHECK(fflush(stdout) == 0);

    int gate = open("/stall-release", O_RDWR | O_CLOEXEC);
    CHECK(gate >= 0);
    int arm = open("/stall-arm", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    CHECK(arm >= 0 && close(arm) == 0);
    // The guard owns the real member sync until both dirty callers are queued.
    // A reply pipe for each caller proves that neither finished during that hold.
    int results[3][2];
    pid_t children[3];
    for (size_t i = 0; i < 3; ++i) CHECK(pipe2(results[i], O_CLOEXEC) == 0);
    children[2] = group_sync_actor(fd[2], results[2][1]);
    char byte;
    CHECK(read(results[2][0], &byte, 1) == 1 && byte == 'i');
    unsigned tries = 0;
    while (access("/stall-ready", F_OK) == -1) {
        CHECK(errno == ENOENT && ++tries < 250);
        CHECK(nanosleep(&(struct timespec){.tv_nsec = 20 * 1000 * 1000}, NULL) == 0);
    }
    for (size_t i = 0; i < 2; ++i) {
        children[i] = group_sync_actor(fd[i], results[i][1]);
        CHECK(read(results[i][0], &byte, 1) == 1 && byte == 'i');
    }
    struct pollfd dirty[2] = {{.fd = results[0][0], .events = POLLIN},
                              {.fd = results[1][0], .events = POLLIN}};
    CHECK(poll(dirty, 2, 250) == 0);
    puts("M2:group-pair-no-early-reply");
    CHECK(write(gate, "g", 1) == 1 && close(gate) == 0);
    for (size_t i = 0; i < 3; ++i) {
        int status;
        CHECK(waitpid(children[i], &status, 0) == children[i] &&
              WIFEXITED(status) && WEXITSTATUS(status) == 0);
        CHECK(read(results[i][0], &byte, 1) == 1 && byte == 's');
    }
    puts("M2:group-pair-acked");
    CHECK(fflush(stdout) == 0);
    // Keep the original three open descriptors and the owner live at the cut.
    for (;;) pause();
}

static size_t damage_selected_body(int raw, unsigned char *image, size_t size,
                                   const unsigned char choice[RAW_CHOICE_BYTES], int root)
{
    uint64_t capacity;
    CHECK(ioctl(raw, BLKGETSIZE64, &capacity) == 0 && capacity == size);
    CHECK(pread(raw, image, size, 0) == (ssize_t)size);
    size_t selected = 0;
    for (size_t i = 294912; i + 173 <= size; i++) {
        if (memcmp(image + i, "VLOSREC1", 8) || memcmp(image + i + 56, "TFSPRCPT", 8) ||
            memcmp(image + i + 16, choice + 8, 8) || memcmp(image + i + 96, "TFSPRC3\0", 8))
            continue;
        CHECK(!selected);
        selected = i;
    }
    CHECK(selected);
    size_t damaged = selected + 96 + 76;
    if (root) {
        // This fixture writes the plain root and its receipt as an adjacent
        // pair. Match the root key, length and birth before changing its body.
        const unsigned char *receipt = image + selected + 96;
        uint64_t len, birth, root_birth, stored_len;
        memcpy(&len, receipt + 60, sizeof len);
        len = le64toh(len);
        CHECK(len >= 16 && selected >= 294912 + 224 && len <= selected - 294912 - 224);
        size_t record = selected - 224 - len;
        const unsigned char *header = image + record;
        memcpy(&birth, choice + 8, sizeof birth);
        memcpy(&root_birth, header + 16, sizeof root_birth);
        memcpy(&stored_len, header + 24, sizeof stored_len);
        CHECK(le64toh(root_birth) + 1 == le64toh(birth) && le64toh(stored_len) == len);
        CHECK(!memcmp(header, "VLOSREC1", 8) && !header[14] && !header[15]);
        CHECK(!memcmp(header + 56, receipt + 8, 32) && !memcmp(header + 96, "TFSPOOL1", 8));
        CHECK(!memcmp(image + selected - 112, "VLOSINT4", 8));
        damaged = record + 96 + 8;
    }
    image[damaged] ^= 0x80;
    CHECK(pwrite(raw, image + damaged, 1, damaged) == 1 && fdatasync(raw) == 0);
    return root ? damaged : selected;
}

static void volume_receipt_body_lost(const char *volume, const char *member,
                                     const char *peer, int damage_peer, int root)
{
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    map_page(fd, 0, 'M', 1);
    map_page(fd, 8 * FRAME, 'N', 1);
    CHECK(fdatasync(fd) == 0);
    const size_t size = 16 << 20;
    const char *paths[2] = {member, peer};
    unsigned char choices[2][3][RAW_CHOICE_BYTES];
    unsigned char *images[2], *after = malloc(size);
    int raw[2], count = peer ? 2 : 1;
    size_t offsets[2] = {0, 0};
    CHECK(after);
    for (int i = 0; i < count; ++i) {
        raw[i] = open(paths[i], O_RDWR | O_NOFOLLOW);
        images[i] = malloc(size);
        CHECK(raw[i] >= 0 && images[i]);
        volume_receipt_peer(paths[i], choices[i], 0);
        if (i == 0 || damage_peer)
            offsets[i] = damage_selected_body(raw[i], images[i], size, choices[i][0], root);
        else
            CHECK(pread(raw[i], images[i], size, 0) == (ssize_t)size);
        CHECK(pread(raw[i], after, size, 0) == (ssize_t)size && !memcmp(images[i], after, size));
        volume_receipt_peer(paths[i], choices[i], 1);
    }
    errno = 0;
    int flush = fdatasync(fd);
    int sync_error = errno;
    if (peer)
        printf("M2:ublk-mirror-clean-body-flush first=%zu second=%zu result=%d errno=%d\n",
               offsets[0], offsets[1], flush, sync_error);
    else if (root)
        printf("M2:ublk-clean-root-flush offset=%zu result=%d errno=%d\n", offsets[0], flush, sync_error);
    else
        printf("M2:ublk-receipt-clean-body-flush offset=%zu result=%d errno=%d\n", offsets[0], flush, sync_error);
    if (flush == -1 && sync_error == EIO) {
        _Alignas(FRAME) unsigned char page[FRAME] = {0};
        CHECK(pwrite(fd, page, FRAME, FRAME) == -1 && errno == EIO);
        CHECK(fdatasync(fd) == -1 && errno == EIO);
    } else {
        CHECK((peer || root) && flush == 0 && sync_error == 0);
    }
    for (int i = 0; i < count; ++i) {
        volume_receipt_peer(paths[i], choices[i], 1);
        CHECK(pread(raw[i], after, size, 0) == (ssize_t)size && !memcmp(images[i], after, size));
        free(images[i]);
        CHECK(close(raw[i]) == 0);
    }
    free(after);
    CHECK(close(fd) == 0);
    if (peer) puts(flush == 0 ? "M2:mirror-body-acked" : "M2:mirror-body-fenced");
}

static void volume_receipt_mate(const char *volume, const char *member, const char *peer,
                                int dirty, int damage)
{
    const off_t first = 282624, stride = 4096;
    unsigned char current[RAW_CHOICE_BYTES], mate[RAW_CHOICE_BYTES], check[RAW_CHOICE_BYTES], erased[RAW_CHOICE_BYTES] = {0};
    unsigned char peer_choices[3][RAW_CHOICE_BYTES];
    _Alignas(FRAME) unsigned char page[FRAME];
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    int raw = open(member, O_RDWR | O_NOFOLLOW);
    CHECK(fd >= 0 && raw >= 0);
    map_page(fd, 0, 'M', 1);
    map_page(fd, 8 * FRAME, 'N', 1);
    CHECK(fdatasync(fd) == 0);
    CHECK(pread(raw, current, sizeof current, first) == sizeof current);
    CHECK(pread(raw, mate, sizeof mate, first + stride) == sizeof mate);
    CHECK(memcmp(current, mate, sizeof current) == 0);
    // The generation is nonzero and little-endian. The mate to the next
    // first write is the slot selected by the current generation parity.
    CHECK(memcmp(current, erased, 8) != 0 && memcmp(current + 8, erased, 8) != 0);
    off_t damaged = first + (current[0] & 1) * stride;
    off_t surviving = first + ((current[0] & 1) ^ 1) * stride;
    CHECK(pread(raw, check, sizeof check, first + 2 * stride) == sizeof check);
    CHECK(memcmp(check, current, sizeof check) == 0);
    if (peer) volume_receipt_peer(peer, peer_choices, 0);
    if (damage) {
        CHECK(pwrite(raw, erased, sizeof erased, damaged) == sizeof erased);
        CHECK(fdatasync(raw) == 0);
        CHECK(pread(raw, check, sizeof check, damaged) == sizeof check);
        CHECK(memcmp(check, erased, sizeof check) == 0);
        puts("M2:ublk-receipt-live-mate-erased");
    }
    memset(page, 'Q', sizeof page);
    if (dirty) CHECK(pwrite(fd, page, FRAME, 0) == FRAME);
    errno = 0;
    int flush = fdatasync(fd);
    int sync_error = errno;
    printf("M2:ublk-receipt-live-mate-flush dirty=%d damage=%d result=%d errno=%d\n",
           dirty, damage, flush, sync_error);
    CHECK(damage ? flush == -1 && sync_error == EIO : flush == 0);
    CHECK(pread(raw, check, sizeof check, surviving) == sizeof check);
    CHECK(memcmp(check, current, sizeof check) == 0);
    CHECK(pread(raw, check, sizeof check, damaged) == sizeof check);
    CHECK(memcmp(check, damage ? erased : current, sizeof check) == 0);
    CHECK(pread(raw, check, sizeof check, first + 2 * stride) == sizeof check);
    CHECK(memcmp(check, current, sizeof check) == 0);
    if (peer) volume_receipt_peer(peer, peer_choices, 1);
    if (damage) {
        CHECK(pwrite(fd, page, FRAME, FRAME) == -1 && errno == EIO);
        CHECK(fdatasync(fd) == -1 && errno == EIO);
    }
    if (!dirty) {
        map_page(fd, 0, 'M', 0);
        map_page(fd, 8 * FRAME, 'N', 0);
    }
    CHECK(close(raw) == 0 && close(fd) == 0);
    puts(damage ? "M2:ublk-receipt-live-mate-refused" : "M2:ublk-receipt-live-mate-healthy");
}

static void volume_receipt_first_lost(const char *volume)
{
    _Alignas(FRAME) unsigned char page[FRAME];
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    map_page(fd, 0, 'M', 1);
    map_page(fd, 8 * FRAME, 'N', 1);
    CHECK(fdatasync(fd) == 0);
    int arm = open("/lose-first-receipt-copy", O_WRONLY | O_CREAT | O_EXCL, 0600);
    CHECK(arm >= 0 && close(arm) == 0);
    map_page(fd, 2 * FRAME, 'Q', 1);
    errno = 0;
    int flush = fdatasync(fd);
    int sync_error = errno;
    printf("M2:ublk-receipt-final-pair-flush result=%d errno=%d\n", flush, sync_error);
    CHECK(flush == -1 && sync_error == EIO);
    memset(page, 'R', sizeof page);
    CHECK(pwrite(fd, page, FRAME, 3 * FRAME) == -1 && errno == EIO);
    CHECK(fdatasync(fd) == -1 && errno == EIO);
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    CHECK(close(fd) == 0);
}

static void volume_span_first_lost(const char *volume)
{
    const char *flag = "/lose-first-span-copy";
    _Alignas(FRAME) unsigned char page[FRAME];
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    map_page(fd, 0, 'M', 1);
    map_page(fd, 8 * FRAME, 'N', 1);
    CHECK(fdatasync(fd) == 0);
    int arm = open(flag, O_WRONLY | O_CREAT | O_EXCL, 0600);
    CHECK(arm >= 0 && close(arm) == 0);
    int written = 0, write_error = 0, flush = 0, sync_error = 0;
    for (unsigned i = 0; i < 2048; ++i) {
        memset(page, 1 + i % 251, sizeof page);
        written = pwrite(fd, page, FRAME, (256 + i % 32) * FRAME);
        write_error = errno;
        flush = written == FRAME ? fdatasync(fd) : -1;
        sync_error = errno;
        if (flush || access(flag, F_OK)) break;
    }
    CHECK(access(flag, F_OK) == -1 && errno == ENOENT);
    printf("M2:ublk-span-final-pair-outcome write=%d errno=%d flush=%d errno=%d\n",
           written, write_error, flush, sync_error);
    if (written == FRAME && !flush) {
        puts("M2:ublk-span-final-pair-unexpected-ack");
        exit(1);
    }
    CHECK((written == -1 && write_error == EIO) ||
          (written == FRAME && flush == -1 && sync_error == EIO));
    CHECK(pwrite(fd, page, FRAME, 3 * FRAME) == -1 && errno == EIO);
    CHECK(fdatasync(fd) == -1 && errno == EIO);
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    CHECK(close(fd) == 0);
}

static void volume_span_mate_lost(const char *volume, const char *member)
{
    const off_t base = 274432, stride = 4096;
    unsigned char prior[88], mate[88], copies[2][88], erased[88] = {0};
    _Alignas(FRAME) unsigned char page[FRAME];
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    int raw = open(member, O_RDWR | O_NOFOLLOW);
    CHECK(fd >= 0 && raw >= 0);
    CHECK(pread(raw, prior, sizeof prior, base) == sizeof prior);
    CHECK(pread(raw, mate, sizeof mate, base + stride) == sizeof mate);
    CHECK(!memcmp(prior, "TFRAWSEL", 8) && memcmp(prior, mate, sizeof prior) == 0);
    // The mate left untouched by the next first write has the current
    // generation's parity. Remove it before any transition work begins.
    size_t lost = prior[8] & 1;
    CHECK(pwrite(raw, erased, sizeof erased, base + (off_t)lost * stride) == sizeof erased);
    CHECK(fdatasync(raw) == 0);
    CHECK(pread(raw, mate, sizeof mate, base + (off_t)lost * stride) == sizeof mate);
    CHECK(memcmp(mate, erased, sizeof mate) == 0);
    puts("M2:ublk-span-live-mate-erased");
    int written = 0, write_error = 0, flush = 0, sync_error = 0;
    for (unsigned i = 0; i < 2048; ++i) {
        memset(page, 1 + i % 251, sizeof page);
        errno = 0;
        written = pwrite(fd, page, FRAME, (256 + i % 32) * FRAME);
        write_error = errno;
        errno = 0;
        flush = written == FRAME ? fdatasync(fd) : -1;
        sync_error = errno;
        for (size_t copy = 0; copy < 2; ++copy)
            CHECK(pread(raw, copies[copy], sizeof copies[copy], base + (off_t)copy * stride) == sizeof copies[copy]);
        if (flush == -1 || written != FRAME) break;
        if (memcmp(copies[lost ^ 1], prior, sizeof prior) || memcmp(copies[lost], erased, sizeof erased)) {
            puts("M2:ublk-span-live-mate-unexpected-advance");
            exit(1);
        }
    }
    int survivor_exact = memcmp(copies[lost ^ 1], prior, sizeof prior) == 0;
    int mate_erased = memcmp(copies[lost], erased, sizeof erased) == 0;
    printf("M2:ublk-span-mate-outcome write=%d errno=%d flush=%d errno=%d survivor=%d mate=%d\n",
           written, write_error, flush, sync_error, survivor_exact, mate_erased);
    CHECK(survivor_exact && mate_erased);
    CHECK((written == -1 && write_error == EIO) || (flush == -1 && sync_error == EIO));
    CHECK(fdatasync(fd) == -1 && errno == EIO);
    CHECK(pwrite(fd, page, FRAME, FRAME) == -1 && errno == EIO);
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    CHECK(close(raw) == 0 && close(fd) == 0);
}

enum span_repair_fault { REPAIR_HEALTHY, REPAIR_LOST_BEFORE, REPAIR_LOST_AT_SYNC };

static void volume_span_repair(const char *volume, const char *member,
                               enum span_repair_fault fault)
{
    const off_t base = 274432, stride = 4096;
    unsigned char copies[2][88], survivor[88], erased[88] = {0};
    _Alignas(FRAME) unsigned char page[FRAME];
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    int raw = open(member, O_RDWR | O_NOFOLLOW);
    CHECK(fd >= 0 && raw >= 0);
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    for (size_t i = 0; i < 2; ++i)
        CHECK(pread(raw, copies[i], sizeof copies[i], base + (off_t)i * stride) == sizeof copies[i]);
    size_t lost = memcmp(copies[0], erased, sizeof erased) == 0 ? 0 : 1;
    CHECK(memcmp(copies[lost], erased, sizeof erased) == 0);
    CHECK(!memcmp(copies[lost ^ 1], "TFRAWSEL", 8));
    memcpy(survivor, copies[lost ^ 1], sizeof survivor);
    if (fault == REPAIR_LOST_BEFORE) {
        CHECK(pwrite(raw, erased, sizeof erased, base + (off_t)(lost ^ 1) * stride) == sizeof erased);
        CHECK(fdatasync(raw) == 0);
        CHECK(pread(raw, copies[lost ^ 1], sizeof erased, base + (off_t)(lost ^ 1) * stride) == sizeof erased);
        CHECK(memcmp(copies[lost ^ 1], erased, sizeof erased) == 0);
        puts("M2:ublk-span-repair-survivor-erased");
    }
    memset(page, 'R', sizeof page);
    errno = 0;
    ssize_t written = pwrite(fd, page, FRAME, 2 * FRAME);
    int write_error = errno;
    errno = 0;
    int sync = written == FRAME ? fdatasync(fd) : -1;
    int sync_error = errno;
    for (size_t i = 0; i < 2; ++i)
        CHECK(pread(raw, copies[i], sizeof copies[i], base + (off_t)i * stride) == sizeof copies[i]);
    if (fault == REPAIR_LOST_BEFORE) {
        if (memcmp(copies[0], erased, sizeof erased) || memcmp(copies[1], erased, sizeof erased)) {
            printf("M2:ublk-span-repair-recreated-witness write=%zd errno=%d sync=%d errno=%d\n",
                   written, write_error, sync, sync_error);
            exit(1);
        }
        printf("M2:ublk-span-repair-refused write=%zd errno=%d sync=%d errno=%d\n",
               written, write_error, sync, sync_error);
        CHECK((written == -1 && write_error == EIO) || (sync == -1 && sync_error == EIO));
        CHECK(pwrite(fd, page, FRAME, 3 * FRAME) == -1 && errno == EIO);
        CHECK(fdatasync(fd) == -1 && errno == EIO);
    } else if (fault == REPAIR_LOST_AT_SYNC) {
        CHECK(!memcmp(copies[lost], survivor, sizeof survivor));
        CHECK(!memcmp(copies[lost ^ 1], erased, sizeof erased));
        printf("M2:ublk-span-repair-sync-loss-outcome write=%zd errno=%d sync=%d errno=%d\n",
               written, write_error, sync, sync_error);
        CHECK((written == -1 && write_error == EIO) ||
              (written == FRAME && sync == -1 && sync_error == EIO));
        CHECK(pwrite(fd, page, FRAME, 3 * FRAME) == -1 && errno == EIO);
        CHECK(fdatasync(fd) == -1 && errno == EIO);
    } else {
        CHECK(written == FRAME && sync == 0);
        CHECK(!memcmp(copies[0], survivor, sizeof survivor));
        CHECK(!memcmp(copies[1], survivor, sizeof survivor));
        map_page(fd, 2 * FRAME, 'R', 0);
        puts("M2:ublk-span-repair-one-copy-exact");
    }
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    CHECK(close(raw) == 0 && close(fd) == 0);
}

static void volume_receipt_repair(const char *volume, const char *member, int fault, int clean)
{
    const off_t base = 282624, stride = 4096;
    unsigned char copies[2][RAW_CHOICE_BYTES], before[RAW_CHOICE_BYTES], erased[RAW_CHOICE_BYTES] = {0};
    _Alignas(FRAME) unsigned char page[FRAME];
    int fd = open(volume, O_RDWR | O_DIRECT | O_NOFOLLOW);
    int raw = open(member, O_RDONLY | O_NOFOLLOW);
    CHECK(fd >= 0 && raw >= 0);
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    for (size_t i = 0; i < 2; ++i)
        CHECK(pread(raw, copies[i], sizeof copies[i], base + (off_t)i * stride) == sizeof copies[i]);
    size_t lost = memcmp(copies[0], erased, sizeof erased) == 0 ? 0 : 1;
    CHECK(!memcmp(copies[lost], erased, sizeof erased));
    memcpy(before, copies[lost ^ 1], sizeof before);
    // The following publication overwrites this repaired slot first.
    CHECK(memcmp(before, erased, 8) && memcmp(before + 8, erased, 8));
    CHECK(lost == ((before[0] + 1U) & 1U));
    memset(page, 'R', sizeof page);
    errno = 0;
    ssize_t written = clean ? 0 : pwrite(fd, page, FRAME, 2 * FRAME);
    int write_error = errno;
    errno = 0;
    int flush = clean || written == FRAME ? fdatasync(fd) : -1;
    int flush_error = errno;
    printf("M2:ublk-receipt-repair-%s%s-outcome write=%zd errno=%d flush=%d errno=%d\n",
           clean ? "clean-" : "", fault ? "sync-loss" : "one", written, write_error, flush, flush_error);
    for (size_t i = 0; i < 2; ++i)
        CHECK(pread(raw, copies[i], sizeof copies[i], base + (off_t)i * stride) == sizeof copies[i]);
    if (fault) {
        CHECK(clean ? flush == -1 && flush_error == EIO :
              (written == -1 && write_error == EIO) ||
              (written == FRAME && flush == -1 && flush_error == EIO));
        CHECK(!memcmp(copies[lost], before, sizeof before));
        CHECK(!memcmp(copies[lost ^ 1], erased, sizeof erased));
        CHECK(pwrite(fd, page, FRAME, 3 * FRAME) == -1 && errno == EIO);
        CHECK(fdatasync(fd) == -1 && errno == EIO);
    } else if (clean) {
        CHECK(flush == 0);
        CHECK(!memcmp(copies[0], before, sizeof before));
        CHECK(!memcmp(copies[1], before, sizeof before));
        map_page(fd, 2 * FRAME, 0, 0);
    } else {
        CHECK(written == FRAME && flush == 0);
        CHECK(memcmp(copies[0], before, sizeof before));
        CHECK(!memcmp(copies[0], copies[1], sizeof copies[0]));
        map_page(fd, 2 * FRAME, 'R', 0);
    }
    map_page(fd, 0, 'M', 0);
    map_page(fd, 8 * FRAME, 'N', 0);
    CHECK(close(raw) == 0 && close(fd) == 0);
}

static void volume_scrub_test(const char *op, const char *path, const char *value)
{
    const int write = !strcmp(op, "volume-scrub-write");
    const int damaged = !strcmp(op, "volume-scrub-live-damage");
    CHECK(write || damaged || !strcmp(op, "volume-scrub-check"));
    CHECK(strlen(value) == 1);
    int fd = open(path, (write ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0);
    if (damaged) {
        _Alignas(FRAME) unsigned char page[FRAME];
        errno = 0;
        CHECK(pread(fd, page, sizeof(page), 0) == -1 && errno == EIO);
    } else {
        map_page(fd, 0, (unsigned char)value[0], write);
    }
    // Use a different sparse leaf so this guard cannot share a payload object.
    map_page(fd, 2 * 1024 * 1024, (unsigned char)value[0] + 1, write);
    if (write) CHECK(fsync(fd) == 0);
    CHECK(close(fd) == 0);
}

static void volume_sparse_batch(const char *path, const char *peer, int write)
{
    const off_t stride = 1024 * 1024;
    int fd = open(path, (write ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
    int sibling = open(peer, (write ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW);
    CHECK(fd >= 0 && sibling >= 0);
    // Keep an unrelated claim outstanding while the sparse batch is admitted.
    map_page(sibling, 0, 0xc3, write);
    for (unsigned i = 0; i < 512; ++i)
        map_page(fd, i * stride, 1 + i % 251, write);
    if (write) {
        CHECK(fsync(fd) == 0);
        CHECK(fsync(sibling) == 0);
    }
    map_page(fd, FRAME, 0, 0);
    map_page(fd, 512 * stride, 0, 0);
    map_page(sibling, FRAME, 0, 0);
    CHECK(close(fd) == 0 && close(sibling) == 0);
}

static void volume_fence(const char *phase, const char *path)
{
    int fd = open(path, O_RDWR | O_DIRECT);
    CHECK(fd >= 0);
    _Alignas(FRAME) unsigned char page[FRAME];
    if (strcmp(phase, "volume-fence-seed") == 0) {
        memset(page, 0x35, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME);
        memset(page, 0x67, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 8 * FRAME) == FRAME);
        CHECK(fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-verify-seed") == 0) {
        fence_pages(fd, 0x35);
    } else if (strcmp(phase, "volume-fence-inventory-churn") == 0) {
        const char *fault = !access("/damage-selected-span-inventory", F_OK) ?
            "/damage-selected-span-inventory" : !access("/damage-selected-span-descriptor", F_OK) ?
            "/damage-selected-span-descriptor" : !access("/damage-selected-receipt-body", F_OK) ?
            "/damage-selected-receipt-body" : !access("/replace-inventory-receipt-selector", F_OK) ?
            "/replace-inventory-receipt-selector" : "/fail-raw-inventory-selector";
        // Force inventory retirement while leaving both acknowledged guards
        // untouched. The fault can arrive on the idle worker or this writer.
        for (unsigned write = 1; write <= 4096; ++write) {
            memset(page, (write % 251) + 1, sizeof(page));
            int issued = pwrite(fd, page, FRAME, (256 + write % 32) * FRAME) == FRAME;
            int synced = issued && fdatasync(fd) == 0;
            if (access(fault, F_OK) != 0) {
                CHECK(errno == ENOENT);
                CHECK(close(fd) == 0);
                return;
            }
            CHECK(synced);
        }
        CHECK(!"inventory fault was not reached");
    } else if (strcmp(phase, "volume-fence-refuse") == 0) {
        fence_pages(fd, 0x35);
        errno = 0;
        int flush = fsync(fd), flush_error = errno;
        memset(page, 0x46, sizeof(page));
        errno = 0;
        ssize_t write_result = pwrite(fd, page, FRAME, 0);
        int write_error = errno;
        printf("M2:ublk-owner-fence-observation flush=%d errno=%d write=%zd errno=%d\n",
               flush, flush_error, write_result, write_error);
        if (flush == 0 || write_result >= 0) puts("M2:ublk-owner-fence-unexpected-success");
        CHECK(flush == -1 && flush_error == EIO && write_result == -1 && write_error == EIO);
        fence_pages(fd, 0x35);
    } else if (strcmp(phase, "volume-fence-recover") == 0) {
        fence_pages(fd, 0x35);
        memset(page, 0x57, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME && fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-after-refusal") == 0) {
        fence_pages(fd, 0x57);
        memset(page, 0x71, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME && fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-verify-after-refusal") == 0) {
        fence_pages(fd, 0x71);
    } else {
        CHECK(strcmp(phase, "volume-fence-verify") == 0);
        fence_pages(fd, 0x57);
    }
    CHECK(close(fd) == 0);
}

#define PRESSURE_FILE_BYTES (1U << 20)
#define PRESSURE_LIMIT 170U

static void pressure_bytes(unsigned int file, unsigned char *buf)
{
    uint64_t word = file + 1U;
    for (size_t pos = 0; pos < PRESSURE_FILE_BYTES; pos += sizeof(word)) {
        word ^= word << 13;
        word ^= word >> 7;
        word ^= word << 17;
        memcpy(buf + pos, &word, sizeof(word));
    }
}

static void pressure(const char *phase, const char *path)
{
    int parent = open(path, O_RDONLY | O_DIRECTORY);
    CHECK(parent >= 0);
    unsigned char *expected = malloc(PRESSURE_FILE_BYTES);
    unsigned char *actual = malloc(PRESSURE_FILE_BYTES);
    CHECK(expected && actual);
    unsigned int acknowledged = 0;
    char name[32];
    if (!strcmp(phase, "fuse-pressure-fill")) {
        for (unsigned int i = 0; i < PRESSURE_LIMIT; ++i) {
            snprintf(name, sizeof(name), "data-%04u", i);
            int fd = openat(parent, name, O_WRONLY | O_CREAT | O_EXCL, 0600);
            CHECK(fd >= 0);
            pressure_bytes(i, expected);
            struct statvfs space;
            CHECK(fstatvfs(fd, &space) == 0);
            CHECK(space.f_frsize != 0 && space.f_bavail <= space.f_bfree &&
                  space.f_bfree <= space.f_blocks);
            uintmax_t available = (uintmax_t)space.f_bavail * space.f_frsize;
            ssize_t n = write(fd, expected, PRESSURE_FILE_BYTES);
            if (n < 0 && errno == ENOSPC) {
                printf("M2:fuse-pressure-available %ju bytes before refusal\n", available);
                // The raw tail bound is not a promise that a write of that size
                // fits: placement, framing and metadata also cost space. Only
                // reject gross overstatement for these two fixed geometries.
                CHECK(available <= 2 * PRESSURE_FILE_BYTES);
                CHECK(close(fd) == 0);
                CHECK(unlinkat(parent, name, 0) == 0);
                CHECK(fsync(parent) == 0);
                printf("M2:fuse-pressure-refused %u MiB\n", acknowledged);
                break;
            }
            CHECK(n == PRESSURE_FILE_BYTES);
            if (fsync(fd) < 0) {
                perror("fuse-pressure: accepted write lost its sync");
                fprintf(stderr, "M2:fuse-pressure-late-refusal %u MiB\n", acknowledged);
                exit(1);
            }
            CHECK(close(fd) == 0);
            CHECK(fsync(parent) == 0);
            ++acknowledged;
            if (acknowledged % 16 == 0) {
                printf("M2:fuse-pressure-progress %u MiB\n", acknowledged);
                fflush(stdout);
            }
        }
        CHECK(acknowledged > 0 && acknowledged < PRESSURE_LIMIT);
    }
    for (unsigned int i = 0; i < PRESSURE_LIMIT; ++i) {
        snprintf(name, sizeof(name), "data-%04u", i);
        int fd = openat(parent, name, O_RDONLY);
        if (fd < 0 && errno == ENOENT) {
            CHECK(!acknowledged || i == acknowledged);
            printf("M2:fuse-pressure-exact %u MiB\n", i);
            CHECK(i > 0);
            break;
        }
        CHECK(fd >= 0);
        pressure_bytes(i, expected);
        size_t pos = 0;
        while (pos < PRESSURE_FILE_BYTES) {
            ssize_t n = read(fd, actual + pos, PRESSURE_FILE_BYTES - pos);
            CHECK(n > 0);
            pos += (size_t)n;
        }
        CHECK(memcmp(expected, actual, PRESSURE_FILE_BYTES) == 0);
        CHECK(read(fd, actual, 1) == 0);
        CHECK(close(fd) == 0);
    }
    CHECK(close(parent) == 0);
    free(actual);
    free(expected);
}

static void fill_mixed_page(char *page, unsigned pattern)
{
    for (unsigned i = 0; i < FRAME; ++i)
        page[i] = (char)((i * 13 + (i >> 5) + pattern) % 251);
}

static void check_mixed_page(const char *surface, unsigned slot, const char *page, unsigned pattern)
{
    char expected[FRAME];
    fill_mixed_page(expected, pattern);
    if (memcmp(page, expected, FRAME) == 0) return;
    for (unsigned i = 0; i < FRAME; ++i) {
        if (page[i] == expected[i]) continue;
        fprintf(stderr, "M2:fuse-mixed-io-mismatch %s page=%u byte=%u actual=%u expected=%u\n",
                surface, slot, i, (unsigned char)page[i], (unsigned char)expected[i]);
        exit(1);
    }
}

static void mixed_file_io(const char *point, int seed)
{
    const unsigned pages = 4;
    const unsigned final[] = {13, 27, 38, 49};
    int dir = open(point, O_RDONLY | O_DIRECTORY);
    CHECK(dir >= 0);
    int fd = openat(dir, "mixed", seed ? O_RDWR | O_CREAT | O_EXCL : O_RDONLY, 0600);
    CHECK(fd >= 0);
    _Alignas(FRAME) char page[FRAME];
    if (seed) {
        for (unsigned i = 0; i < pages; ++i) {
            fill_mixed_page(page, i + 1);
            CHECK(pwrite(fd, page, FRAME, i * FRAME) == FRAME);
        }
        CHECK(fsync(fd) == 0 && fsync(dir) == 0);
        char *mapped = mmap(NULL, pages * FRAME, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        CHECK(mapped != MAP_FAILED);
        int direct = openat(dir, "mixed", O_RDWR | O_DIRECT);
        CHECK(direct >= 0 && (fcntl(direct, F_GETFL) & O_DIRECT));
        for (unsigned i = 0; i < pages; ++i)
            check_mixed_page("mapping-before-edits", i, mapped + i * FRAME, i + 1);

        fill_mixed_page(page, final[0]);
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME);
        check_mixed_page("buffered-write-to-mapping", 0, mapped, final[0]);
        fill_mixed_page(mapped + FRAME, 19);
        CHECK(pread(direct, page, FRAME, 0) == FRAME);
        check_mixed_page("buffered-write-to-direct-read", 0, page, final[0]);
        CHECK(pread(direct, page, FRAME, FRAME) == FRAME);
        check_mixed_page("mapped-write-to-direct-read", 1, page, 19);

        // Replace a cached mapped page and preserve a separate dirty page.
        fill_mixed_page(mapped + 3 * FRAME, final[3]);
        for (unsigned i = 1; i < 3; ++i) {
            fill_mixed_page(page, final[i]);
            CHECK(pwrite(direct, page, FRAME, i * FRAME) == FRAME);
            check_mixed_page("direct-write-to-mapping", i, mapped + i * FRAME, final[i]);
            CHECK(pread(fd, page, FRAME, i * FRAME) == FRAME);
            check_mixed_page("direct-write-to-buffered-read", i, page, final[i]);
        }
        check_mixed_page("direct-write-preserved-dirty-neighbor", 3, mapped + 3 * FRAME, final[3]);
        CHECK(msync(mapped, pages * FRAME, MS_SYNC) == 0);
        CHECK(fsync(fd) == 0 && fsync(dir) == 0);
        puts("M2:fuse-mixed-io-acked-with-mapping-held");
        CHECK(fflush(stdout) == 0);
        // No close, unmap, or export before the host cuts the guest.
        for (;;) pause();
    }
    struct stat attr;
    CHECK(fstat(fd, &attr) == 0 && attr.st_size == pages * FRAME);
    for (unsigned i = 0; i < pages; ++i) {
        CHECK(pread(fd, page, FRAME, i * FRAME) == FRAME);
        check_mixed_page("cold-read", i, page, final[i]);
    }
    CHECK(close(fd) == 0 && close(dir) == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc >= 3);
    int record = strcmp(argv[1], "write") == 0;
    if (strcmp(argv[1], "with-ublk-allocation-lock") == 0) {
        // Keep the real allocation lock held until the attach client exits.
        int fd = open("/dev/ublk-control", O_RDONLY);
        CHECK(fd >= 0 && flock(fd, LOCK_EX | LOCK_NB) == 0);
        CHECK(execvp(argv[2], &argv[2]) == 0);
    } else if (strcmp(argv[1], "syncdir") == 0 && argc == 3) {
        int dir = open(argv[2], O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 0);
        CHECK(fsync(dir) == 0);
        CHECK(close(dir) == 0);
    } else if (strcmp(argv[1], "expect-erofs") == 0 && argc == 3) {
        CHECK(open(argv[2], O_WRONLY | O_CREAT | O_EXCL, 0600) == -1 && errno == EROFS);
    } else if (argc == 3 && (!strcmp(argv[1], "fuse-mixed-io-seed") ||
                              !strcmp(argv[1], "fuse-mixed-io-cold"))) {
        mixed_file_io(argv[2], !strcmp(argv[1], "fuse-mixed-io-seed"));
    } else if (strncmp(argv[1], "fuse-pressure-", 14) == 0 && argc == 3)
        pressure(argv[1], argv[2]);
    else if (strcmp(argv[1], "owner-loss-fuse") == 0 && argc == 3)
        owner_loss(argv[2], 0, 0);
    else if (strcmp(argv[1], "owner-loss-ublk") == 0 && argc == 3)
        owner_loss(argv[2], 1, 0);
    else if (strcmp(argv[1], "owner-loss-retired-ublk") == 0 && argc == 3)
        owner_loss(argv[2], 1, 1);
    else if (strcmp(argv[1], "volume-sibling-held") == 0 && argc == 4) {
        CHECK(strlen(argv[2]) == 1 && strlen(argv[3]) == 1);
        int flags = fcntl(9, F_GETFL);
        CHECK(flags >= 0 && fcntl(9, F_SETFL, flags | O_DIRECT) == 0);
        unsigned char old = (unsigned char)argv[2][0], next = (unsigned char)argv[3][0];
        map_page(9, 0, old, 0);
        map_page(9, 8 * FRAME, old + 1, 0);
        map_page(9, 0, next, 1);
        map_page(9, 8 * FRAME, next + 1, 1);
        CHECK(fsync(9) == 0);
    } else if (((argc == 5 || argc == 6) && !strcmp(argv[1], "volume-group-cut")) ||
               (argc == 5 && !strcmp(argv[1], "volume-group-check"))) {
        const char *paths[3] = {argv[2], argv[3], argv[4]};
        volume_group(paths, !strcmp(argv[1], "volume-group-cut"), argc == 6 ? argv[5] : NULL);
    } else if (strcmp(argv[1], "volume-sparse-batch-write") == 0 && argc == 4)
        volume_sparse_batch(argv[2], argv[3], 1);
    else if (strcmp(argv[1], "volume-sparse-batch-check") == 0 && argc == 4)
        volume_sparse_batch(argv[2], argv[3], 0);
    else if (strcmp(argv[1], "volume-receipt-mate-lost") == 0 && argc == 4)
        volume_receipt_mate(argv[2], argv[3], NULL, 1, 1);
    else if (strcmp(argv[1], "volume-receipt-clean-body-lost") == 0 && argc == 4)
        volume_receipt_body_lost(argv[2], argv[3], NULL, 0, 0);
    else if (strcmp(argv[1], "volume-receipt-clean-root-lost") == 0 && argc == 4)
        volume_receipt_body_lost(argv[2], argv[3], NULL, 0, 1);
    else if ((strcmp(argv[1], "volume-mirror-body-one") == 0 ||
              strcmp(argv[1], "volume-mirror-body-both") == 0) && argc == 5)
        volume_receipt_body_lost(argv[2], argv[3], argv[4], strcmp(argv[1], "volume-mirror-body-both") == 0, 0);
    else if ((strcmp(argv[1], "volume-mirror-root-one") == 0 ||
              strcmp(argv[1], "volume-mirror-root-both") == 0) && argc == 5)
        volume_receipt_body_lost(argv[2], argv[3], argv[4], strcmp(argv[1], "volume-mirror-root-both") == 0, 1);
    else if ((strcmp(argv[1], "volume-receipt-clean-lost") == 0 ||
              strcmp(argv[1], "volume-receipt-clean-healthy") == 0) && (argc == 4 || argc == 5))
        volume_receipt_mate(argv[2], argv[3], argc == 5 ? argv[4] : NULL, 0,
                            strcmp(argv[1], "volume-receipt-clean-lost") == 0);
    else if (strcmp(argv[1], "volume-receipt-check") == 0 && argc == 4) {
        CHECK(strlen(argv[3]) == 1);
        volume_check_sparse(argv[2], argv[3][0], argv[3][0] + 1);
    }
    else if (strcmp(argv[1], "volume-receipt-first-lost") == 0 && argc == 3)
        volume_receipt_first_lost(argv[2]);
    else if (strcmp(argv[1], "volume-receipt-final-recovered") == 0 && argc == 3) {
        int fd = open(argv[2], O_RDONLY | O_DIRECT | O_NOFOLLOW);
        map_page(fd, 2 * FRAME, 'Q', 0);
        CHECK(close(fd) == 0);
    } else if (strcmp(argv[1], "volume-span-first-lost") == 0 && argc == 3)
        volume_span_first_lost(argv[2]);
    else if (strcmp(argv[1], "volume-span-mate-lost") == 0 && argc == 4)
        volume_span_mate_lost(argv[2], argv[3]);
    else if (strncmp(argv[1], "volume-span-repair-", 19) == 0 && argc == 4) {
        const char *arm = argv[1] + 19;
        CHECK(!strcmp(arm, "one") || !strcmp(arm, "lost") || !strcmp(arm, "sync-loss"));
        volume_span_repair(argv[2], argv[3], !strcmp(arm, "one") ? REPAIR_HEALTHY :
                           !strcmp(arm, "lost") ? REPAIR_LOST_BEFORE : REPAIR_LOST_AT_SYNC);
    } else if (strcmp(argv[1], "volume-span-repaired-page") == 0 && argc == 3) {
        int fd = open(argv[2], O_RDONLY | O_DIRECT | O_NOFOLLOW);
        map_page(fd, 2 * FRAME, 'R', 0);
        CHECK(close(fd) == 0);
    } else if (strncmp(argv[1], "volume-receipt-repair-", 22) == 0 && argc == 4) {
        const char *arm = argv[1] + 22;
        int clean = strncmp(arm, "clean-", 6) == 0;
        if (clean) arm += 6;
        CHECK(!strcmp(arm, "one") || !strcmp(arm, "sync-loss"));
        volume_receipt_repair(argv[2], argv[3], !strcmp(arm, "sync-loss"), clean);
    } else if (strcmp(argv[1], "volume-receipt-repair-cold-hole") == 0 && argc == 3) {
        int fd = open(argv[2], O_RDONLY | O_DIRECT | O_NOFOLLOW);
        CHECK(fd >= 0);
        map_page(fd, 2 * FRAME, 0, 0);
        CHECK(close(fd) == 0);
    } else if (strncmp(argv[1], "volume-scrub-", 13) == 0 && argc == 4)
        volume_scrub_test(argv[1], argv[2], argv[3]);
    else if (!strcmp(argv[1], "member-sync") && argc == 3) {
        int fd = open(argv[2], O_RDWR | O_NOFOLLOW);
        CHECK(fd >= 0);
        CHECK(fsync(fd) == 0);
        CHECK(close(fd) == 0);
    } else if (!strcmp(argv[1], "volume-dsync") && argc == 4) {
        CHECK(!strcmp(argv[3], "healthy") || !strcmp(argv[3], "fault"));
        volume_dsync(argv[2], !strcmp(argv[3], "fault"));
    } else if (!strcmp(argv[1], "expect-readonly-block") && argc == 3) {
        int fd = open(argv[2], O_RDWR | O_DIRECT | O_NOFOLLOW);
        if (fd < 0) {
            CHECK(errno == EROFS || errno == EPERM);
        } else {
            _Alignas(FRAME) unsigned char page[FRAME] = {0};
            CHECK(pwrite(fd, page, sizeof page, 0) == -1 && (errno == EROFS || errno == EPERM));
            CHECK(close(fd) == 0);
        }
    } else if (!strcmp(argv[1], "volume-dsync-check") && argc == 4) {
        CHECK(!strcmp(argv[3], "healthy") || !strcmp(argv[3], "fault"));
        volume_check_sparse(argv[2], !strcmp(argv[3], "fault") ? 'G' : 'M', 'H');
    } else if (strncmp(argv[1], "volume-sibling-", 15) == 0 && argc == 4)
        volume_sibling(argv[1], argv[2], argv[3]);
    else if (strcmp(argv[1], "volume-fence-signal-held") == 0 && argc == 3) {
        int flags = fcntl(9, F_GETFL);
        CHECK(flags >= 0 && fcntl(9, F_SETFL, flags | O_DIRECT) == 0);
        _Alignas(FRAME) unsigned char page[FRAME];
        fence_pages(9, 0x57);
        memset(page, 0x71, sizeof(page));
        CHECK(pwrite(9, page, FRAME, 0) == FRAME && fsync(9) == 0);
    } else if (strcmp(argv[1], "volume-fence-held-verify") == 0 && argc == 3)
        fence_pages(9, 0x57);
    else if (strncmp(argv[1], "volume-reuse-", 13) == 0 && (argc == 3 || argc == 4))
        volume_reuse(argv[1], argv[2], argc == 4 ? argv[3] : NULL);
    else if (strncmp(argv[1], "volume-map-", 11) == 0 && argc == 3)
        volume_map(argv[1], argv[2]);
    else if (strncmp(argv[1], "volume-fence-", 13) == 0 && argc == 3)
        volume_fence(argv[1], argv[2]);
    else if (strncmp(argv[1], "fuse-", 5) == 0 && argc == 3)
        ordinary_file_case(argv[2], argv[1]);
    else if (strcmp(argv[1], "corrupt") == 0 && argc == 4)
        deny_corruption(argv[2], argv[3]);
    else if (strcmp(argv[1], "corrupt-volume") == 0 && argc == 4)
        deny_volume_corruption(argv[2], argv[3]);
    else {
        CHECK(record || strcmp(argv[1], "verify") == 0);
        if (argc == 3)
            file_case(argv[2], record);
        else {
            CHECK(argc == 4);
            block_case(argv[2], argv[3], record);
        }
    }
}
