// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/uio.h>
#include <unistd.h>

#define RAW_CHOICE_BYTES 216

static int exact_member(int fd, const char *member) {
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    return !strcmp(member, actual);
}

/* A test-only gate before the real member sync. Do not stop the process:
 * requests on other FUSE sessions and the owner workers stay runnable. */
static int stall_member_path(int fd, int second_gate, const char *member) {
    static atomic_flag taken[3] = {ATOMIC_FLAG_INIT, ATOMIC_FLAG_INIT, ATOMIC_FLAG_INIT};
    const char *arm = getenv(second_gate == 2 ? "TIDEFS_TEST_DISJOINT_ARM"
        : second_gate ? "TIDEFS_TEST_SYNC_ARM" : "TIDEFS_TEST_STALL_ARM");
    const char *ready = getenv(second_gate == 2 ? "TIDEFS_TEST_DISJOINT_READY"
        : second_gate ? "TIDEFS_TEST_SYNC_READY" : "TIDEFS_TEST_STALL_READY");
    const char *release = getenv(second_gate == 2 ? "TIDEFS_TEST_DISJOINT_RELEASE"
        : second_gate ? "TIDEFS_TEST_SYNC_RELEASE" : "TIDEFS_TEST_STALL_RELEASE");
    if (!member || !arm || !ready || !release || access(arm, F_OK)) return 0;
    const char *worker = getenv("TIDEFS_TEST_STALL_WORKER");
    if (!worker && second_gate == 0) worker = getenv("TIDEFS_TEST_STALL_FIRST_WORKER");
    if (worker) {
        char name[16];
        if (prctl(PR_GET_NAME, name) || strncmp(worker, name, strlen(worker))) return 0;
    }

    if (!exact_member(fd, member) || atomic_flag_test_and_set(&taken[second_gate])) return 0;

    int gate = open(release, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    int marker = open(ready, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (gate < 0 || marker < 0 || close(marker)) _exit(191);
    struct pollfd wait = {.fd = gate, .events = POLLIN};
    int result;
    do { result = poll(&wait, 1, 15000); } while (result < 0 && errno == EINTR);
    char byte;
    if (result != 1 || read(gate, &byte, 1) != 1 || close(gate)) _exit(192);
    if (byte == 'e' && getenv("TIDEFS_TEST_STALL_FAIL_SYNC")) return 1;
    if (byte != 'g') _exit(192);
    return 0;
}

static int stall_member(int fd, int second_gate) {
    return stall_member_path(fd, second_gate, getenv("TIDEFS_TEST_STALL_MEMBER"));
}

// Arm the second read only after the first gate is held.
static int stall_payload_read(int fd) {
    if (getenv("TIDEFS_TEST_STALL_SECOND_READ") && stall_member(fd, 2)) return 1;
    return stall_member(fd, 0);
}

/* Observe only the unique payload witness on the exact member. B's marker
 * is created after the actual syscall covers its witness, never on entry. */
static const char first_payload[] = "tidefs:ordinary:placement:file:A!";
static const char second_payload[] = "tidefs:ordinary:placement:file:B!";
static const char payload_prefix[] = "tidefs:ordinary:placement:file:";

static int before_member_write(int fd, const void *buf, size_t count) {
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    if (!getenv("TIDEFS_TEST_PLACED_B") || !member || count < sizeof first_payload - 1 ||
        !memmem(buf, count, payload_prefix, sizeof payload_prefix - 1) ||
        !exact_member(fd, member)) return 0;
    if (memmem(buf, count, first_payload, sizeof first_payload - 1) && stall_member(fd, 0))
        _exit(197);
    return 1;
}

static void after_member_write(const void *buf, ssize_t written) {
    if (written < (ssize_t)(sizeof second_payload - 1) ||
        !memmem(buf, (size_t)written, second_payload, sizeof second_payload - 1)) return;
    int previous_errno = errno;
    int marker = open(getenv("TIDEFS_TEST_PLACED_B"), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (marker < 0) {
        if (errno != EEXIST) _exit(198);
    } else if (close(marker)) {
        _exit(198);
    }
    errno = previous_errno;
}

static ssize_t selector_write_error(const char *marker_path) {
    int marker = open(marker_path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (marker < 0 || close(marker)) _exit(191);
    errno = EIO;
    return -1;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(199);
    int probe = before_member_write(fd, buf, count);
    /* Match the first normal selector write, not the prepare witness. */
    const char *fault = getenv("TIDEFS_TEST_SELECTOR_WRITE_ERROR_MARKER");
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
    static atomic_flag selector_fault = ATOMIC_FLAG_INIT;
    static atomic_flag peer_fault = ATOMIC_FLAG_INIT;
    const char *peer = getenv("TIDEFS_TEST_SELECTOR_WRITE_ERROR_PEER");
    const char *peer_marker = getenv("TIDEFS_TEST_SELECTOR_WRITE_ERROR_PEER_MARKER");
    int at_selector = arm && count == RAW_CHOICE_BYTES &&
        (offset == 282624 || offset == 286720) && !access(arm, F_OK);
    const char *reclaim_ready = getenv("TIDEFS_TEST_IDLE_READY_WRITER");
    if (reclaim_ready && at_selector && gettid() != getpid() && !access(reclaim_ready, F_OK)
        && stall_member(fd, 1)) _exit(196);
    int match = at_selector && fault && member && exact_member(fd, member);
    int before = getenv("TIDEFS_TEST_FAIL_BEFORE_SELECTOR") != NULL;
    if (before && at_selector && peer && peer_marker && exact_member(fd, peer) &&
        !atomic_flag_test_and_set(&peer_fault)) return selector_write_error(peer_marker);
    if (before && match && !atomic_flag_test_and_set(&selector_fault)) return selector_write_error(fault);
    ssize_t result = real(fd, buf, count, offset);
    if (match && !before && result == RAW_CHOICE_BYTES && !atomic_flag_test_and_set(&selector_fault))
        return selector_write_error(fault);
    if (probe && result > 0 && (size_t)result == count) after_member_write(buf, result);
    return result;
}

ssize_t write(int fd, const void *buf, size_t count) {
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(199);
    // Fail before even the header so the other member can hold the only
    // complete new reservation regardless of guest/device write caching.
    const unsigned char *header = buf;
    const char *ceiling_trace = getenv("TIDEFS_TEST_CEILING_APPEND_LOG");
    int ceiling = count == 96 && (getenv("TIDEFS_TEST_STALL_CEILING_APPEND") ||
                  getenv("TIDEFS_TEST_ARM_CEILING_SYNC") || ceiling_trace) && !memcmp(header, "VLOSREC1", 8) &&
                  !memcmp(header + 56, "TFSPRGHW", 8);
    if (ceiling && getenv("TIDEFS_TEST_STALL_CEILING_APPEND") && stall_member(fd, 0)) {
        errno = EIO;
        return -1;
    }
    int probe = before_member_write(fd, buf, count);
    ssize_t result = real(fd, buf, count);
    const char *ceiling_member = getenv("TIDEFS_TEST_STALL_MEMBER");
    if (ceiling && result == 96 && ceiling_trace && ceiling_member && exact_member(fd, ceiling_member)) {
        int saved = errno;
        int log = open(ceiling_trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
        if (log < 0 || write(log, "r", 1) != 1 || close(log)) _exit(191);
        errno = saved;
    }
    if (ceiling && result == 96 && getenv("TIDEFS_TEST_ARM_CEILING_SYNC")) {
        const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
        if (member && exact_member(fd, member)) {
            const char *path = getenv("TIDEFS_TEST_STALL_ARM");
            if (!path) _exit(191);
            int arm = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
            if (arm < 0 || close(arm)) _exit(191);
        }
    }
    if (probe && result > 0 && (size_t)result == count) after_member_write(buf, result);
    return result;
}

/* Armed only after the reserved writer wakes and the other read replies.
 * Refuse a historical receipt header, not a post-selection readback. */
static int fail_reserved_history(ssize_t (*read_at)(int, void *, size_t, off64_t),
                                 int fd, const unsigned char *header, ssize_t n) {
    const char *arm = getenv("TIDEFS_TEST_RESERVED_HISTORY_FAULT");
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    if (!arm || !member || n != 96 || memcmp(header, "VLOSREC1", 8) || header[15] != 2 ||
        memcmp(header + 56, "TFSPRCPT", 8) || !exact_member(fd, member)) return 0;
    const char *again = getenv("TIDEFS_TEST_RESERVED_HISTORY_FAULT_AGAIN");
    const char *hit = getenv("TIDEFS_TEST_RESERVED_HISTORY_HIT");
    if (access(arm, F_OK)) {
        arm = again;
        hit = getenv("TIDEFS_TEST_RESERVED_HISTORY_HIT_AGAIN");
    }
    unsigned char selected[RAW_CHOICE_BYTES];
    if (!arm || !hit || access(arm, F_OK) ||
        read_at(fd, selected, sizeof selected, 282624) != sizeof selected) return 0;
    uint64_t birth = 0, current = 0;
    for (unsigned i = 0; i < 8; ++i) {
        birth |= (uint64_t)header[16 + i] << (8 * i);
        current |= (uint64_t)selected[8 + i] << (8 * i);
    }
    return birth < current && rename(arm, hit) == 0;
}

/* A normal manifested chunk is 128 KiB. Ignore the header, receipt and
 * manifest reads, and hold the first sizeable payload pread instead. */
/* Count only the exact committed root after the peer fault. */
static void count_guarded_map_root(int fd, const void *buf, ssize_t result, off64_t offset) {
    const char *trace = getenv("TIDEFS_TEST_GUARDED_MAP_READS");
    const char *fault = getenv("TIDEFS_TEST_SHORT_PEER_MAP");
    if (!trace || !fault || access(fault, F_OK) || result < 8) return;
    const char *bytes = buf;
    size_t start = result >= 104 && !memcmp(bytes + 96, "TFSVMAP1", 8) ? 96 : 0;
    if (memcmp(bytes + start, "TFSVMAP1", 8)) return;
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    const char *peer = getenv("TIDEFS_TEST_STALL_MAP_PEER");
    const char *target = member && exact_member(fd, member) ? getenv("TIDEFS_TEST_GUARDED_MAP_OFFSET")
        : peer && exact_member(fd, peer) ? getenv("TIDEFS_TEST_GUARDED_MAP_PEER_OFFSET") : NULL;
    if (!target) return;
    FILE *file = fopen(target, "r");
    unsigned long long wanted;
    if (!file || fscanf(file, "%llu", &wanted) != 1 || fclose(file)) _exit(197);
    if ((unsigned long long)offset + start != wanted) return;
    int log = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (log < 0 || write(log, "r", 1) != 1 || close(log)) _exit(197);
}

/* A test can distinguish an attached filesystem from the primary by a
 * manifest row that references its uniquely seeded, retained chunk. */
static int idle_manifest_matches(const char *bytes, size_t size) {
    const char *path = getenv("TIDEFS_TEST_IDLE_MANIFEST_KEY");
    if (!path) return 1;
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    unsigned char key[32];
    if (fd < 0 || read(fd, key, sizeof key) != sizeof key || close(fd)) _exit(191);
    for (size_t row = 36; row + 44 <= size; row += 44) {
        if (bytes[row] == 5 && bytes[row + 1] == 0 && !memcmp(bytes + row + 4, key, sizeof key)) return 1;
    }
    return 0;
}

/* Stop counting at the first strict anchor check, before retirement can
 * select queue cleanup and legitimately start a different walk. */
static int observe_idle_envelope(const char *log_path, off64_t offset, size_t start, int is_manifest) {
    const char *path = getenv("TIDEFS_TEST_IDLE_ENVELOPE_OFFSETS");
    const char *visit = getenv("TIDEFS_TEST_IDLE_ENVELOPE_VISIT");
    FILE *file = fopen(path, "r");
    unsigned long long envelope, anchor;
    if (!file || fscanf(file, "%llu %llu", &envelope, &anchor) != 2 || fclose(file)) _exit(191);
    if ((uint64_t)offset == anchor) {
        int marker = open(visit, O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
        if (marker < 0 || close(marker)) _exit(191);
    }
    if (!is_manifest || (uint64_t)offset + start != envelope) return 0;
    if (access(visit, F_OK)) {
        int log = open(log_path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
        if (log < 0 || write(log, "r", 1) != 1 || close(log)) _exit(191);
    }
    return 1;
}

static void stall_exact_read(int fd, uint64_t first, uint64_t second) {
    const char *offset_file = getenv("TIDEFS_TEST_STALL_EXACT_READ_OFFSET");
    const char *arm_exact = getenv("TIDEFS_TEST_STALL_ARM");
    const char *member_exact = getenv("TIDEFS_TEST_STALL_MEMBER");
    const char *exact_peer = getenv("TIDEFS_TEST_EXACT_READ_PEER");
    if (exact_peer && exact_member(fd, exact_peer)) {
        member_exact = exact_peer;
        offset_file = getenv("TIDEFS_TEST_EXACT_READ_PEER_OFFSET");
    }
    if (offset_file && arm_exact && member_exact && !access(arm_exact, F_OK)
        && exact_member(fd, member_exact)) {
        FILE *target = fopen(offset_file, "r");
        unsigned long long wanted;
        if (!target || fscanf(target, "%llu", &wanted) != 1 || fclose(target)) _exit(197);
        if ((first == wanted || second == wanted)
            && (!getenv("TIDEFS_TEST_IDLE_READY_WRITER") || gettid() == getpid())
            && stall_member_path(fd, 0, member_exact)) _exit(196);
    }
}

static void stall_shrink_tail(int fd, const char *bytes, size_t count) {
    static const char witness[] = "tidefs:truncate:retained-tail";
    if (count >= 44 + sizeof witness - 1 && !memcmp(bytes, "VFSCHNK1", 8)
        && !memcmp(bytes + 44, witness, sizeof witness - 1) && stall_member(fd, 0)) _exit(196);
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(195);
    stall_exact_read(fd, (uint64_t)offset, (uint64_t)offset);
    const char *manifest = getenv("TIDEFS_TEST_STALL_MANIFEST");
    if (manifest) {
        ssize_t result = real(fd, buf, count, offset);
        if (fail_reserved_history(real, fd, buf, result)) {
            errno = EIO;
            return -1;
        }
        count_guarded_map_root(fd, buf, result, offset);
        const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
        const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
        if (!strcmp(manifest, "idle-envelope")) {
            const char *bytes = buf;
            size_t start = result >= 104 && !memcmp(bytes + 96, "VLFSPLAN", 8) ? 96 : 0;
            const char *trace = getenv("TIDEFS_TEST_IDLE_ENVELOPE_READS");
            int is_manifest = result >= (ssize_t)(start + 8) && !memcmp(bytes + start, "VLFSPLAN", 8);
            if (gettid() == getpid() && member && arm && !access(arm, F_OK) && exact_member(fd, member)) {
                int matched = trace ? observe_idle_envelope(trace, offset, start, is_manifest)
                    : is_manifest && idle_manifest_matches(bytes + start, (size_t)result - start);
                if (matched && stall_member(fd, 0)) _exit(196);
            }
            start = result >= 104 && !memcmp(bytes + 96, "VFSCMAN", 7) ? 96 : 0;
            if (trace && !getenv("TIDEFS_TEST_IDLE_READY_WRITER") && gettid() != getpid()
                && result >= (ssize_t)(start + 8)
                && !memcmp(bytes + start, "VFSCMAN", 7) && stall_member(fd, 1)) _exit(196);
            return result;
        }
        if (!strcmp(manifest, "shrink-tail")) {
            const char *bytes = buf;
            size_t start = result >= 104 && !memcmp(bytes + 96, "VFSCHNK1", 8) ? 96 : 0;
            if (result > 0) stall_shrink_tail(fd, bytes + start, (size_t)result - start);
            return result;
        }
        int second_receipt = !strcmp(manifest, "receipt-second");
        int map = !strcmp(manifest, "volume-map");
        int leaf = !strcmp(manifest, "volume-leaf");
        if (map || leaf || second_receipt || !strcmp(manifest, "receipt")) {
            const char *path = getenv((map || leaf) ? "TIDEFS_TEST_STALL_MAP_OFFSET" : "TIDEFS_TEST_STALL_RECEIPT_OFFSET");
            const char *receipt_member = getenv("TIDEFS_TEST_STALL_RECEIPT_MEMBER");
            if (!(map || leaf) && receipt_member) member = receipt_member;
            const char *peer = (map || leaf) ? getenv("TIDEFS_TEST_STALL_MAP_PEER") : NULL;
            if (peer && exact_member(fd, peer)) {
                member = peer;
                path = getenv("TIDEFS_TEST_STALL_MAP_PEER_OFFSET");
            }
            const char *magic = map ? "TFSVMAP1" : leaf ? "TFSVSP01" : "TFSPRC3\0";
            const char *bytes = buf;
            size_t start = result >= 104 && !memcmp(bytes + 96, magic, 8) ? 96 : 0;
            if (result >= (ssize_t)(start + 8) && !memcmp(bytes + start, magic, 8)
                && path && member && arm && !access(arm, F_OK) && exact_member(fd, member)) {
                FILE *target = fopen(path, "r");
                unsigned long long wanted;
                if (!target || fscanf(target, "%llu", &wanted) != 1 || fclose(target)) _exit(197);
                const char *disjoint = map ? getenv("TIDEFS_TEST_DISJOINT_OFFSET") : NULL;
                if (disjoint) {
                    FILE *other = fopen(disjoint, "r");
                    unsigned long long at;
                    if (!other || fscanf(other, "%llu", &at) != 1 || fclose(other)) _exit(197);
                    if ((unsigned long long)offset + start == at && stall_member_path(fd, 2, member)) _exit(196);
                }
                static atomic_uint reads = 0;
                int matched = (unsigned long long)offset + start == wanted;
                const char *short_peer = peer && member == peer ? getenv("TIDEFS_TEST_SHORT_PEER_MAP") : NULL;
                static atomic_flag shortened_peer = ATOMIC_FLAG_INIT;
                if (matched && short_peer && !atomic_flag_test_and_set(&shortened_peer)) {
                    int marker = open(short_peer, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
                    if (marker < 0 || close(marker)) _exit(197);
                    return result - 1;
                }
                const char *trace = getenv("TIDEFS_TEST_VOLUME_NODE_READS");
                if (matched && trace) {
                    int log = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
                    if (log < 0 || write(log, "r", 1) != 1 || close(log)) _exit(197);
                }
                if (matched && atomic_fetch_add(&reads, 1) == (unsigned)second_receipt) {
                    const char *short_marker = map ? getenv("TIDEFS_TEST_SHORT_MAP_MARKER") : NULL;
                    if (short_marker) {
                        int marker = open(short_marker, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
                        if (marker < 0 || close(marker)) _exit(197);
                        return result - 1;
                    }
                    if (stall_member_path(fd, 0, member)) _exit(196);
                }
            }
            return result;
        }
        /* Small raw reads may include the current 96-byte record header;
         * compare physical payload offsets in either read form. */
        const char *bytes = buf;
        size_t start = result >= 104 && !memcmp(bytes + 96, "VFSCMAN", 7) ? 96 : 0;
        if (result >= (ssize_t)(start + 8) && !memcmp(bytes + start, "VFSCMAN", 7)
            && (bytes[start + 7] == '1' || bytes[start + 7] == '2')
            && member && arm && !access(arm, F_OK) && exact_member(fd, member)) {
            // Hold the requested physical read after arm. For the second
            // read, require the same payload offset as the first.
            static _Atomic int64_t first = -1;
            int64_t seen = -1;
            int64_t payload = offset + start;
            int initial = atomic_compare_exchange_strong(&first, &seen, payload);
            const char *trace = getenv("TIDEFS_TEST_OLD_MANIFEST_READS");
            if (trace && (initial || seen == payload)) {
                int log = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
                if (log < 0 || write(log, "r", 1) != 1 || close(log)) _exit(197);
            }
            if ((!strcmp(manifest, "first") ? initial : !initial && seen == payload)
                && stall_member(fd, 0)) _exit(196);
        }
        return result;
    }
    const char *minimum = getenv("TIDEFS_TEST_STALL_READ_MIN");
    size_t min_read = minimum ? strtoul(minimum, NULL, 10) : 128 * 1024;
    if (getenv("TIDEFS_TEST_STALL_READ") && count >= min_read && stall_payload_read(fd)) _exit(196);
    return real(fd, buf, count, offset);
}

ssize_t preadv(int fd, const struct iovec *iov, int count, off_t offset) {
    ssize_t (*real)(int, const struct iovec *, int, off_t) = dlsym(RTLD_NEXT, "preadv");
    if (!real) _exit(195);
    // Only the pinned payload transfer uses this header and tail shape.
    if (count != 2 || iov[0].iov_len != 96 || !iov[1].iov_len)
        return real(fd, iov, count, offset);
    stall_exact_read(fd, (uint64_t)offset, (uint64_t)offset + iov[0].iov_len);
    const char *manifest = getenv("TIDEFS_TEST_STALL_MANIFEST");
    const char *minimum = getenv("TIDEFS_TEST_STALL_READ_MIN");
    size_t min_read = minimum ? strtoul(minimum, NULL, 10) : 128 * 1024;
    if (!manifest && getenv("TIDEFS_TEST_STALL_READ") && iov[1].iov_len >= min_read
        && stall_payload_read(fd)) _exit(196);
    const char *marker = getenv("TIDEFS_TEST_SHORT_VECTORED_FRAME");
    const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    if (marker && arm && member && !access(arm, F_OK) && exact_member(fd, member)) {
        static atomic_flag taken = ATOMIC_FLAG_INIT;
        if (!atomic_flag_test_and_set(&taken)) {
            struct iovec short_iov[2] = { iov[0], iov[1] };
            short_iov[1].iov_len--;
            int witness = open(marker, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
            if (witness < 0 || close(witness)) _exit(191);
            return real(fd, short_iov, count, offset);
        }
    }
    ssize_t result = real(fd, iov, count, offset);
    const char *trace = getenv("TIDEFS_TEST_FIXED_REPLY_TRANSFERS");
    const char *worker = getenv("TIDEFS_TEST_STALL_FIRST_WORKER");
    if (trace && worker && arm && member && !access(arm, F_OK) && exact_member(fd, member)) {
        char name[16];
        if (!prctl(PR_GET_NAME, name) && !strncmp(worker, name, strlen(worker))) {
            int log = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
            if (log < 0 || dprintf(log, "%d %zd\n", gettid(), result) < 0 || close(log)) _exit(197);
        }
    }
    if (manifest && !strcmp(manifest, "shrink-tail") && result > (ssize_t)iov[0].iov_len)
        stall_shrink_tail(fd, iov[1].iov_base, (size_t)result - iov[0].iov_len);
    return result;
}

static void count_cold_member_sync(int fd) {
    const char *path = getenv("TIDEFS_TEST_COLD_SYNC_LOG");
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
    if (!path || !member || !arm || access(arm, F_OK) || !exact_member(fd, member)) return;
    int saved = errno;
    int log = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (log < 0 || write(log, "s", 1) != 1 || close(log)) _exit(191);
    errno = saved;
}

static int receipt_prepay_sync_gate(int fd) {
    static atomic_uint count;
    const char *nth = getenv("TIDEFS_TEST_PREPAY_SYNC_ORDINAL");
    const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    return !nth || (arm && member && !access(arm, F_OK) && exact_member(fd, member)
        && atomic_fetch_add(&count, 1) + 1 == strtoul(nth, NULL, 10));
}

int fsync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(193);
    count_cold_member_sync(fd);
    if (!getenv("TIDEFS_TEST_IDLE_ENVELOPE_READS")
        && !getenv("TIDEFS_TEST_IDLE_READY_WRITER") && !getenv("TIDEFS_TEST_PLACED_B")
        && !getenv("TIDEFS_TEST_STALL_CEILING_APPEND") && receipt_prepay_sync_gate(fd) && stall_member(fd, getenv("TIDEFS_TEST_STALL_READ") != NULL
                                                    || getenv("TIDEFS_TEST_STALL_MANIFEST") != NULL)) {
        errno = EIO;
        return -1;
    }
    if ((getenv("TIDEFS_TEST_SYNC_FOLLOWUP") && stall_member(fd, 1))
        || (getenv("TIDEFS_TEST_SYNC_DISJOINT") && stall_member(fd, 2))) {
        errno = EIO;
        return -1;
    }
    return real(fd);
}

int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(194);
    count_cold_member_sync(fd);
    if (!getenv("TIDEFS_TEST_IDLE_ENVELOPE_READS")
        && !getenv("TIDEFS_TEST_IDLE_READY_WRITER") && !getenv("TIDEFS_TEST_PLACED_B")
        && !getenv("TIDEFS_TEST_STALL_CEILING_APPEND") && receipt_prepay_sync_gate(fd) && stall_member(fd, getenv("TIDEFS_TEST_STALL_READ") != NULL
                                                    || getenv("TIDEFS_TEST_STALL_MANIFEST") != NULL)) {
        errno = EIO;
        return -1;
    }
    if ((getenv("TIDEFS_TEST_SYNC_FOLLOWUP") && stall_member(fd, 1))
        || (getenv("TIDEFS_TEST_SYNC_DISJOINT") && stall_member(fd, 2))) {
        errno = EIO;
        return -1;
    }
    return real(fd);
}
