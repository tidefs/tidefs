/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <errno.h>
#include <execinfo.h>
#include <link.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static _Thread_local int root_fd = -1;
static _Thread_local off_t root_offset;
static _Thread_local uint64_t root_generation;
static _Thread_local unsigned char root_key[32];
static _Thread_local int receipt_fd = -1;
static _Thread_local off_t receipt_offset;
static _Thread_local uint64_t receipt_generation;
static _Thread_local int shared_prepare;
static _Thread_local int shared_dependencies;
// Installed singleton witness: count reads of the exact newly appended
// root frame up to the first selecting write, not of its predecessor.
static _Thread_local struct {
    int fd;
    off64_t start, root, root_end;
    size_t len;
    uint64_t receipt_birth;
    unsigned int prefixes, extra;
} root_readback = { .fd = -1 };
// Only the mirror witness is shared: the owner appends the two prefixes,
// either thread can sync a member, and the owner checks before selection.
// Do not hold this lock across media I/O.
static pthread_mutex_t mirror_lock = PTHREAD_MUTEX_INITIALIZER;
static struct mirror_prepare {
    int fd;
    dev_t device;
    uint64_t birth, generation;
    pid_t sync_tid;
} mirror_prepare[2] = {{.fd = -1}, {.fd = -1}};
static int reclaim_page_cut_claimed;

// Hold the old owner only after its successful export reply was written.
// This keeps its admin client thread alive while the successor imports.
static void hold_export_reply(const void *buf, ssize_t n)
{
    const char message[] = "live owner shutdown and Pool export completed";
    if (n <= 0 || !memmem(buf, (size_t)n, message, sizeof(message) - 1) ||
        unlink("/arm-owner-handoff") != 0)
        return;
    int ready = open("/owner-reply-held", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (ready < 0 || close(ready)) _exit(93);
    for (unsigned i = 0; i < 500; ++i) {
        if (access("/release-owner-reply", F_OK) == 0) return;
        usleep(20000);
    }
    _exit(94);
}

ssize_t send(int fd, const void *buf, size_t count, int flags)
{
    ssize_t (*real)(int, const void *, size_t, int) = dlsym(RTLD_NEXT, "send");
    if (!real) _exit(93);
    ssize_t n = real(fd, buf, count, flags);
    hold_export_reply(buf, n);
    return n;
}

static int is_pool_root(const unsigned char *header, size_t len)
{
    return len >= 18 && memcmp(header, "TFSPOOL1", 8) == 0 &&
           (header[8] == 2 || header[8] == 3) && header[9] == 0;
}

static void mark(const char *which, off_t offset, uint64_t generation)
{
    int console = open("/dev/console", O_WRONLY);
    if (console < 0 || dprintf(console, "M2:%s offset=%lld generation=%llu\n", which,
                              (long long)offset, (unsigned long long)generation) <= 0)
        _exit(26);
    close(console);
}

// Gate just the scrub command's worker after it reads a volume map and
// releases the owner lock. The test never changes the read or the pin.
static _Thread_local int release_scrub_request, release_scrub_map;

/* Each admin connection is served by one worker. Match its request before
 * allowing the target member sync to consume the one-shot close fault. */
static _Thread_local const char *close_sync_fault;

ssize_t recv(int fd, void *buf, size_t count, int flags)
{
    ssize_t (*real)(int, void *, size_t, int) = dlsym(RTLD_NEXT, "recv");
    if (!real) _exit(92);
    ssize_t n = real(fd, buf, count, flags);
    if (n > 0 && !access("/arm-release-scrub", F_OK) &&
        memmem(buf, n, "\"command\":\"volume_scrub\"", sizeof("\"command\":\"volume_scrub\"") - 1)) {
        const char *target = access("/sustained-pinned", F_OK) == 0 ? "\"v\"" : "\"pinned\"";
        release_scrub_request = memmem(buf, n, target, strlen(target)) != NULL;
    }
    if (n > 0) {
        if (!access("/fail-secondary-close-sync", F_OK) &&
            memmem(buf, n, "\"command\":\"pool_export\"", sizeof("\"command\":\"pool_export\"") - 1))
            close_sync_fault = "/fail-secondary-close-sync";
        if (!access("/fail-root-close-sync", F_OK) &&
            memmem(buf, n, "\"command\":\"filesystem_unmount\"", sizeof("\"command\":\"filesystem_unmount\"") - 1))
            close_sync_fault = "/fail-root-close-sync";
    }
    return n;
}

/* Refuse the new disk's queue open, not its control open or the kernel's
 * STOP/DEL. Atomically consume the arm before touching the result. */
int open64(const char *path, int flags, ...)
{
    int (*real)(const char *, int, ...) = dlsym(RTLD_NEXT, "open64");
    if (!real) _exit(92);
    if (!strcmp(path, "/sys/class/ublk-char/ublkc0") && (flags & O_ACCMODE) == O_RDONLY &&
        !unlink("/fail-named-slot-pin")) {
        struct stat slot;
        if (stat(path, &slot) || !S_ISDIR(slot.st_mode)) _exit(92);
        mark("ublk-named-slot-pin-injected", 0, EIO);
        errno = EIO;
        return -1;
    }
    if (!strcmp(path, "/dev/ublkc0") && (flags & O_ACCMODE) == O_RDWR &&
        !unlink("/fail-named-queue-open")) {
        struct stat node;
        if (stat(path, &node) || !S_ISCHR(node.st_mode)) _exit(92);
        mark("ublk-named-queue-open-injected", 0, EIO);
        errno = EIO;
        return -1;
    }
    if ((flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE) {
        va_list args;
        va_start(args, flags);
        mode_t mode = va_arg(args, mode_t);
        va_end(args);
        return real(path, flags, mode);
    }
    return real(path, flags);
}

int sched_yield(void)
{
    int (*real)(void) = dlsym(RTLD_NEXT, "sched_yield");
    if (!real) _exit(93);
    if (release_scrub_map && unlink("/arm-release-scrub") == 0) {
        release_scrub_map = 0;
        mark("mixed-release-scrub-paused", 0, 0);
        int ready = open("/release-scrub-paused", O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (ready < 0 || close(ready)) _exit(94);
        int limit = access("/sustained-pinned", F_OK) == 0 ? 24000 : 600;
        for (int i = 0; access("/resume-release-scrub", F_OK); ++i) {
            if (i == limit) _exit(95);
            usleep(50000);
        }
    }
    return real();
}

/* Stop the installed owner before either publication, with the guest and
 * Linux kernel still alive. The same test distinguishes a pending record
 * written before allocation from the final disk record after START_DEV. */
int rename(const char *old, const char *new)
{
    int (*real)(const char *, const char *) = dlsym(RTLD_NEXT, "rename");
    if (!real) _exit(70);
    const char *basename = strrchr(new, '/');
    if (basename && !strncmp(new, "/run/tidefs/pools/", sizeof("/run/tidefs/pools/") - 1)) {
        if ((!strcmp(basename, "/owner.json") && unlink("/pause-ublk-before-slot") == 0) ||
            (!strcmp(basename, "/ublk-disk") && !access("/sys/class/block/ublkb0", F_OK) &&
             unlink("/pause-ublk-after-start") == 0)) {
            int marker = open("/ublk-startup-paused", O_WRONLY | O_CREAT | O_EXCL, 0600);
            if (marker < 0 || close(marker)) _exit(71);
            if (kill(getpid(), SIGSTOP)) _exit(72);
        }
    }
    return real(old, new);
}

/* Leave the published record on tmpfs after disk deletion and Pool release. */
int unlink(const char *path)
{
    int (*real)(const char *) = dlsym(RTLD_NEXT, "unlink");
    if (!real) _exit(70);
    const char *basename = strrchr(path, '/');
    if (basename && !strncmp(path, "/run/tidefs/pools/", sizeof("/run/tidefs/pools/") - 1) &&
        !strcmp(basename, "/ublk-disk") && real("/arm-ublk-record-unlink") == 0) {
        int marker = open("/ublk-record-unlink-held", O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (marker < 0 || close(marker)) _exit(71);
        if (kill(getpid(), SIGSTOP)) _exit(72);
    }
    return real(path);
}

static _Thread_local int short_export_fd = -1;
static _Thread_local int export_rollback_fd = -1;

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(20);
    if (fd == short_export_fd) {
        short_export_fd = -1;
        if (unlink("/fail-label-rollback-sync") == 0) export_rollback_fd = fd;
        mark("ublk-retired-short-label-write", 0, 0);
        errno = EIO;
        return -1;
    }
    if (count > 408 && !memcmp(buf, "VBFS", 4) &&
        ((const unsigned char *)buf)[297] == 1 &&
        (access("/fail-retired-export", F_OK) == 0 ||
         access("/short-retired-export", F_OK) == 0)) {
        struct stat opened, member;
        if (fstat(fd, &opened) || stat("/dev/vda", &member) ||
            !S_ISBLK(opened.st_mode) || opened.st_rdev != member.st_rdev ||
            access("/sys/class/block/ublkb0", F_OK) == 0 ||
            access("/sys/class/ublk-char/ublkc0", F_OK) == 0)
            _exit(51);
        if (unlink("/short-retired-export") == 0) {
            // Change the state byte, not the later checksum. Fail the
            // continuation of this short write, not the first write call.
            if (real(fd, buf, 320) != 320) _exit(52);
            short_export_fd = fd;
            return 320;
        } else {
            if (unlink("/fail-retired-export")) _exit(52);
            mark("ublk-retired-before-label-export", 0, 0);
        }
        errno = EIO;
        return -1;
    }
    ssize_t n = real(fd, buf, count);
    hold_export_reply(buf, n);
    // The reclaim cut waits for a complete one-member dependency batch,
    // even when an ordinary checkpoint between batches uses separate writes.
    if (n >= 0 && is_pool_root(buf, n) && access("/arm", F_OK) == 0 &&
        access("/cut-reclaim-page-one-member", F_OK) != 0) {
        struct stat opened;
        if (fstat(fd, &opened) || !S_ISBLK(opened.st_mode)) _exit(21);
        if (access("/mixed-erasure", F_OK) == 0) {
            // Placement, not the sync order, chooses the member containing
            // the start of the encoded root. Require a framed data shard.
            unsigned char header[96];
            off_t offset = lseek(fd, 0, SEEK_CUR) - n - (off_t)sizeof(header);
            if (pread(fd, header, sizeof(header), offset) != sizeof(header) ||
                memcmp(header, "VLOSREC1", 8) || header[15] != 0 ||
                memcmp(header + 56, "TFSPSHRD", 8)) _exit(41);
        } else {
            struct stat target;
            const char *member = access("/cut-on-b", F_OK) == 0 ? "/dev/vdb" : "/dev/vda";
            if (stat(member, &target)) _exit(21);
            if (opened.st_rdev != target.st_rdev) return n;
        }
        if (root_fd != -1) _exit(21);
        root_fd = fd;
        root_offset = lseek(fd, 0, SEEK_CUR) - n;
        memcpy(&root_generation, (const char *)buf + 10, sizeof(root_generation));
        root_generation = le64toh(root_generation);
        if (root_offset < 96 || !root_generation) _exit(22);
        if (access("/observe-receipt", F_OK) == 0) {
            unsigned char header[96];
            if (pread(fd, header, sizeof(header), root_offset - sizeof(header)) != sizeof(header) ||
                memcmp(header, "VLOSREC1", 8) != 0) _exit(27);
            memcpy(root_key, header + 56, sizeof(root_key));
        }
    } else if (root_fd == fd && n >= 56 && access("/observe-receipt", F_OK) == 0 &&
               memcmp(buf, "TFSPRC3\0", 8) == 0 &&
               memcmp((const char *)buf + 8, root_key, sizeof(root_key)) == 0) {
        if (receipt_fd != -1) _exit(28);
        receipt_fd = fd;
        receipt_offset = lseek(fd, 0, SEEK_CUR) - n;
        memcpy(&receipt_generation, (const char *)buf + 48, sizeof(receipt_generation));
        receipt_generation = le64toh(receipt_generation);
        if (receipt_offset < 96 || !receipt_generation) _exit(29);
    }
    return n;
}

// Direct raw members may stage two complete frames and the zero stop header in
// one positioned write. Check the record framing and exact logical key;
// do not identify a root or a receipt by magic found inside user data.
static uint64_t le64_at(const unsigned char *p)
{
    uint64_t value;
    memcpy(&value, p, sizeof(value));
    return le64toh(value);
}

// Bind the successful barrier to the record and block device present
// before it started. A new append cannot inherit an old sync observation.
static int observe_mirror_sync(int (*sync)(int), int fd)
{
    if (access("/require-mirror-batch", F_OK) != 0) return sync(fd);
    struct stat opened;
    if (fstat(fd, &opened) || !S_ISBLK(opened.st_mode)) return sync(fd);
    pthread_mutex_lock(&mirror_lock);
    int i = mirror_prepare[0].fd == fd && mirror_prepare[0].device == opened.st_rdev ? 0 :
            mirror_prepare[1].fd == fd && mirror_prepare[1].device == opened.st_rdev ? 1 : -1;
    struct mirror_prepare before = i < 0 ? (struct mirror_prepare){0} : mirror_prepare[i];
    pthread_mutex_unlock(&mirror_lock);
    int rc = sync(fd);
    if (rc != 0 || i < 0) return rc;
    pthread_mutex_lock(&mirror_lock);
    struct mirror_prepare *now = &mirror_prepare[i];
    if (now->fd == before.fd && now->device == before.device &&
        now->birth == before.birth && now->generation == before.generation && !now->sync_tid)
        now->sync_tid = gettid();
    pthread_mutex_unlock(&mirror_lock);
    return rc;
}

static int ordinary_fuse_before_selector(void)
{
    return access("/fuse-before-selector", F_OK) == 0;
}

static int ordinary_fuse_receipt_observe(void)
{
    return access("/fuse-receipt-observe", F_OK) == 0;
}

static void observe_checkpoint_batch(int fd, const unsigned char *buf, size_t count,
                                     off64_t base)
{
    enum { HEADER = 96, OVERHEAD = HEADER + 16 + 112 };
    if (count < 2 * OVERHEAD + HEADER || memcmp(buf, "VLOSREC1", 8)) return;
    int require_mirror = access("/require-mirror-batch", F_OK) == 0;
    int count_root = access("/count-prepared-root-readback", F_OK) == 0;
    int want_prefix = count_root || access("/mixed-single-prefix", F_OK) == 0;
    size_t root = 0, records = 0;
    const unsigned char *dependency = NULL, *first_dependency = NULL, *reclaim_page = NULL;
    int reclaim_index = 0;
    uint64_t first_birth = le64_at(buf + 16);
    // Walk only complete physical record frames. A user payload that
    // contains matching magic cannot arm the checkpoint witness. A mirror
    // write may start with the root or with dependency/receipt pairs.
    if (want_prefix || ((require_mirror || ordinary_fuse_before_selector() || ordinary_fuse_receipt_observe()) &&
                        !is_pool_root(buf + HEADER, count - HEADER))) {
        while (root < count - HEADER) {
            size_t remaining = count - HEADER - root;
            const unsigned char *candidate = buf + root;
            if (remaining < OVERHEAD || memcmp(candidate, "VLOSREC1", 8) ||
                candidate[15] || le64_at(candidate + 16) != first_birth + records) return;
            uint64_t len = le64_at(candidate + 24);
            if (len > remaining - OVERHEAD) return;
            if (is_pool_root(candidate + HEADER, len)) break;
            // Every ordinary dependency is immediately followed by its own
            // receipt. Confirm its key and the encoding at that exact birth.
            if (records & 1) {
                if (len < 56 || memcmp(candidate + HEADER, "TFSPRC3\0", 8) ||
                    memcmp(candidate + HEADER + 8, dependency + 56, 32)) return;
            } else {
                dependency = candidate;
                if (!first_dependency) first_dependency = candidate;
                if (len >= 8 && !memcmp(candidate + HEADER, "VLFSRQI1", 8)) {
                    reclaim_index = 1;
                    if (first_dependency != candidate) reclaim_page = first_dependency;
                }
            }
            root += OVERHEAD + len;
            ++records;
        }
        if (!records || (records & 1)) return;
    }
    int dependency_only = root == count - HEADER;
    if (require_mirror && dependency_only && reclaim_index && reclaim_page && records == 4 &&
        access("/cut-reclaim-page-one-member", F_OK) == 0) {
        struct stat target, opened;
        const char *member = access("/cut-on-b", F_OK) == 0 ? "/dev/vdb" : "/dev/vda";
        if (stat(member, &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode)) _exit(98);
        if (opened.st_rdev == target.st_rdev) {
            pthread_mutex_lock(&mirror_lock);
            int winner = !reclaim_page_cut_claimed;
            reclaim_page_cut_claimed = 1;
            pthread_mutex_unlock(&mirror_lock);
            if (!winner) for (;;) pause();
            int (*sync)(int) = dlsym(RTLD_NEXT, "fdatasync");
            unsigned char *readback = malloc(count);
            if (!sync || !readback || sync(fd) || pread(fd, readback, count, base) != (ssize_t)count ||
                memcmp(readback, buf, count)) _exit(98);
            int console = open("/dev/console", O_WRONLY);
            if (console < 0 || dprintf(console, "M2:reclaim-page-key ") <= 0) _exit(98);
            for (size_t i = 0; i < 32; ++i)
                if (dprintf(console, "%02x", reclaim_page[56 + i]) != 2) _exit(98);
            if (dprintf(console, "\n") != 1 || close(console)) _exit(98);
            mark("reclaim-page-first-member-synced", base, first_birth);
            for (;;) pause();
        }
    }
    if (dependency_only) return;
    if (root > count - 2 * OVERHEAD - HEADER) return;
    const unsigned char *root_frame = buf + root;
    if (root_frame[15] || !is_pool_root(root_frame + HEADER, count - root - HEADER)) return;
    uint64_t root_len = le64_at(root_frame + 24);
    if (root_len < 18 || root_len > count - root - 2 * OVERHEAD - HEADER) return;
    size_t receipt = root + OVERHEAD + root_len;
    const unsigned char *row = buf + receipt;
    uint64_t receipt_len = le64_at(row + 24);
    if (receipt_len < 77 || receipt_len != count - receipt - OVERHEAD - HEADER ||
        memcmp(row, "VLOSREC1", 8) || row[15] != 2 ||
        le64_at(row + 16) != le64_at(root_frame + 16) + 1 ||
        memcmp(row + 56, "TFSPRCPT", 8) ||
        memcmp(row + HEADER, "TFSPRC3\0", 8) ||
        memcmp(row + HEADER + 8, root_frame + 56, 32)) return;
    for (size_t i = count - HEADER; i < count; ++i) if (buf[i]) return;
    struct stat target, opened;
    const char *member = access("/cut-on-b", F_OK) == 0 ? "/dev/vdb" : "/dev/vda";
    if (stat(member, &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode)) _exit(37);
    if (require_mirror) {
        struct stat left, right;
        if (stat("/dev/vda", &left) || stat("/dev/vdb", &right)) _exit(73);
        int member = opened.st_rdev == left.st_rdev ? 0 : opened.st_rdev == right.st_rdev ? 1 : -1;
        if (member >= 0) {
            pthread_mutex_lock(&mirror_lock);
            mirror_prepare[member] = (struct mirror_prepare){
                .fd = fd, .device = opened.st_rdev,
                .birth = le64_at(row + 16), .generation = le64_at(row + HEADER + 48),
            };
            pthread_mutex_unlock(&mirror_lock);
        }
        return;
    }
    if (opened.st_rdev != target.st_rdev) return;
    if (root_fd != -1) _exit(38);
    if (count_root) {
        if (root_readback.fd != -1) _exit(86);
        root_readback.fd = fd;
        root_readback.start = base;
        root_readback.len = count;
        root_readback.root = base + root;
        root_readback.root_end = base + receipt;
        root_readback.receipt_birth = le64_at(row + 16);
    }
    if (ordinary_fuse_before_selector() || ordinary_fuse_receipt_observe()) {
        root_readback.receipt_birth = le64_at(row + 16);
        receipt_offset = base + receipt + HEADER;
    }
    root_fd = fd;
    root_offset = base + root + HEADER;
    root_generation = le64_at(root_frame + HEADER + 10);
    shared_dependencies = want_prefix;
    shared_prepare = 1;
    if (!root_generation) _exit(39);
    if (access("/observe-receipt", F_OK) == 0) {
        receipt_fd = fd;
        receipt_offset = base + receipt + HEADER;
        receipt_generation = le64_at(row + HEADER + 48);
        if (!receipt_generation) _exit(40);
    }
}

// Raw receipt selector has two 216-byte copies at the next two sectors
// after the Store's raw span selectors. Verify actual authority bytes
// before reporting the test cut, and never intercept unrelated writes.
#define RAW_CHOICE_BYTES 216
#define SPAN_CHOICE_BYTES 88

static _Thread_local int selector_fd = -1;
static _Thread_local off_t selector_offset;
static _Thread_local uint64_t selector_generation;
static _Thread_local unsigned char selector_bytes[RAW_CHOICE_BYTES];
static _Thread_local unsigned char selector_prior[RAW_CHOICE_BYTES];
static _Thread_local int named_pack_selector;
static _Thread_local int singleton_prefix_selector;

// Lose completion of the resize's selecting barrier, not a trailing
// full sync that the verified raw singleton can omit.
static _Thread_local int resize_fd = -1;
static _Thread_local off64_t resize_first_offset;
static _Thread_local unsigned char resize_choice[RAW_CHOICE_BYTES];
static _Thread_local int resize_pair_written;

// A real member I/O erases the first copy during the second selecting sync.
// This is an injected media error, not a cut between the ordered writes.
static _Thread_local int lose_first_fd = -1;
static _Thread_local off64_t lose_first_offset;
static _Thread_local unsigned char lose_first_expected[RAW_CHOICE_BYTES];
static _Thread_local size_t lose_first_len;

// Cold selector repair: after the missing mate is durable, erase and sync the
// original survivor. The owner must check the final pair before selection.
static _Thread_local int lose_repair_survivor;


static int executable_bias(struct dl_phdr_info *info, size_t size, void *target)
{
    (void)size;
    if (*info->dlpi_name) return 0;
    *(uintptr_t *)target = info->dlpi_addr;
    return 1;
}

static int fail_clean_ublk_sync(int fd)
{
    const char *arm = "/fail-clean-ublk-sync";
    if (access(arm, F_OK)) return 0;
    struct stat target, opened;
    if (stat("/dev/vda", &target) || fstat(fd, &opened) ||
        !S_ISBLK(opened.st_mode) || opened.st_rdev != target.st_rdev) return 0;
    uintptr_t bias = 0;
    unsigned long start, bytes;
    FILE *symbols = fopen("/clean-ublk-flush-symbol", "r");
    if (!symbols || fscanf(symbols, "%lx %lx", &start, &bytes) != 2 || !bytes ||
        fclose(symbols) || !dl_iterate_phdr(executable_bias, &bias)) _exit(97);
    // Only the volume flush stack can consume the fault, not idle reclaim,
    // a filesystem sync, or the mount owner's ordinary housekeeping.
    void *stack[64];
    int count = backtrace(stack, 64);
    for (int i = 0; i < count; ++i) {
        uintptr_t pc = (uintptr_t)stack[i] - bias;
        if (pc - start >= bytes || unlink(arm)) continue;
        mark("clean-ublk-member-sync-injected", 0, 0);
        errno = EIO;
        return 1;
    }
    return 0;
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(43);
    if (fail_clean_ublk_sync(fd)) return -1;
    if (fd == export_rollback_fd) {
        export_rollback_fd = -1;
        mark("ublk-retired-label-rollback-sync-failed", 0, 0);
        errno = EIO;
        return -1;
    }
    const char *fault = "/fail-mixed-drain-sync";
    if (access(fault, F_OK) != 0 && syscall(SYS_gettid) != getpid()) {
        /* The main thread closes FUSE; only a carrier worker can consume
         * the shutdown fault. The shell checks the actual final-flush error. */
        fault = "/fail-mixed-shutdown-sync";
    }
    if (access(fault, F_OK) != 0) fault = close_sync_fault;
    if (fault && access(fault, F_OK) == 0) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) == 0 && fstat(fd, &opened) == 0 &&
            S_ISBLK(opened.st_mode) && opened.st_rdev == target.st_rdev &&
            unlink(fault) == 0) {
            const char *phase = "mixed-drain-member-sync-injected";
            if (!strcmp(fault, "/fail-secondary-close-sync"))
                phase = "secondary-close-member-sync-injected";
            else if (!strcmp(fault, "/fail-root-close-sync"))
                phase = "root-close-member-sync-injected";
            mark(phase, 0, 0);
            errno = EIO;
            return -1;
        }
    }
    int rc = observe_mirror_sync(real, fd);
    if (rc == 0) {
        if (fd == root_fd && shared_prepare && access("/observe-receipt", F_OK) != 0 &&
            !ordinary_fuse_before_selector() && !ordinary_fuse_receipt_observe() &&
            access("/arm", F_OK) == 0) {
            unsigned char header[18];
            if (pread(fd, header, sizeof(header), root_offset) != sizeof(header) ||
                !is_pool_root(header, sizeof(header)) || le64_at(header + 10) != root_generation)
                _exit(75);
            mark("fuse-root-payload-durable", root_offset, root_generation);
            for (;;) pause();
        }
    }
    return rc;
}

/* Damage the selected predecessor, returning the changed byte in a
 * successful read. Only an agreed pair on the guest test disk arms this
 * fault; a successor with just one selecting write cannot trigger it.
 * The retry arm fails the exact selected inventory read without altering it. */
static int selected_metadata_fault(int fd, void *buf, size_t count, off64_t offset,
    ssize_t (*get)(int, void *, size_t, off64_t))
{
    static _Thread_local uint64_t tip, generation, inventory_len, selected_birth, tail_len;
    static _Thread_local off64_t tail;
    const char *descriptor = "/damage-selected-span-descriptor";
    const char *inventory = "/damage-selected-span-inventory";
    const char *receipt = "/damage-selected-receipt-body";
    const char *retry = "/fail-idle-checkpoint-predecessor-once";
    if (count == 88 && offset == 278528) {
        tip = inventory_len = selected_birth = 0;
        tail = 0;
        if ((access(descriptor, F_OK) && access(inventory, F_OK) && access(receipt, F_OK) && access(retry, F_OK)) ||
            memcmp(buf, "TFRAWSEL", 8)) return 0;
        struct stat target, opened;
        unsigned char mate[88];
        if (stat("/dev/vda", &target) || fstat(fd, &opened)) _exit(92);
        if (!S_ISBLK(opened.st_mode) || opened.st_rdev != target.st_rdev ||
            get(fd, mate, sizeof mate, 274432) != sizeof mate || memcmp(buf, mate, sizeof mate))
            return 0;
        generation = le64_at((unsigned char *)buf + 8);
        tip = le64_at((unsigned char *)buf + 16);
        return 0;
    }
    if (!tip) return 0;
    const char *arm = NULL;
    if (offset == (off64_t)tip && count == 144 && !memcmp(buf, "TFRAWDES", 8)) {
        inventory_len = le64_at((unsigned char *)buf + 72);
        if (inventory_len) arm = descriptor;
    } else if (offset == (off64_t)(tip + 4096) && count == inventory_len) {
        if (!access(retry, F_OK)) {
            unsigned char receipt[RAW_CHOICE_BYTES], mate[RAW_CHOICE_BYTES];
            if (get(fd, receipt, sizeof receipt, 282624) != sizeof receipt ||
                get(fd, mate, sizeof mate, 286720) != sizeof mate ||
                memcmp(receipt, mate, sizeof receipt)) _exit(95);
            FILE *observed = fopen("/checkpoint-predecessor-observed", "wx");
            if (!observed || fprintf(observed, "%llu %llu\n",
                    (unsigned long long)generation,
                    (unsigned long long)le64_at(receipt + 8)) < 0 ||
                fclose(observed) || unlink(retry)) _exit(96);
            tip = 0;
            mark("ublk-idle-checkpoint-predecessor-read-failed", offset, generation);
            return 1;
        }
        arm = inventory;
    } else if (inventory_len && count == RAW_CHOICE_BYTES && offset == 286720 && !access(receipt, F_OK)) {
        unsigned char mate[RAW_CHOICE_BYTES];
        if (get(fd, mate, sizeof mate, 282624) == sizeof mate && !memcmp(buf, mate, sizeof mate))
            selected_birth = le64_at((unsigned char *)buf + 8);
    } else if (selected_birth && count == 96 && !memcmp(buf, "VLOSREC1", 8) &&
               !memcmp((unsigned char *)buf + 56, "TFSPRCPT", 8) &&
               le64_at((unsigned char *)buf + 16) == selected_birth) {
        // Replay skips the PUT body. Match only the full exact receipt tail.
        tail = offset + 96;
        tail_len = le64_at((unsigned char *)buf + 24) + 16 + 112;
    } else if (tail && offset == tail && count == tail_len) {
        arm = receipt;
    }
    if (!arm || unlink(arm)) return 0;
    tip = 0;
    ssize_t (*put)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    int (*sync)(int) = dlsym(RTLD_NEXT, "fdatasync");
    unsigned char *byte = buf;
    *byte ^= 1;
    if (!put || !sync || put(fd, byte, 1, offset) != 1 || sync(fd)) _exit(93);
    mark("raw-inventory-selected-metadata-damaged", offset, generation);
    return 0;
}

/* The first pressure checkpoint authenticates its nominated 4 KiB
 * omissions before staging any successor. Restrict this arm to the initial
 * raw span; the consumer checks that retry omits this exact frame birth. */
static int fail_omission_read(int fd, size_t count, off64_t offset,
    ssize_t (*get)(int, void *, size_t, off64_t))
{
    const char *arm = "/fail-idle-checkpoint-omission-once";
    if (count != 4096 + 16 + 112 || offset < 96 || access(arm, F_OK)) return 0;
    struct stat target, opened;
    if (stat("/dev/vda", &target) || fstat(fd, &opened)) _exit(97);
    if (!S_ISBLK(opened.st_mode) || opened.st_rdev != target.st_rdev) return 0;
    unsigned char header[96], span[88], span_mate[88], receipt[RAW_CHOICE_BYTES], receipt_mate[RAW_CHOICE_BYTES];
    if (get(fd, header, sizeof header, offset - 96) != sizeof header ||
        memcmp(header, "VLOSREC1", 8) || le64_at(header + 24) != 4096 ||
        get(fd, span, sizeof span, 274432) != sizeof span ||
        get(fd, span_mate, sizeof span_mate, 278528) != sizeof span_mate ||
        memcmp(span, "TFRAWSEL", 8) || memcmp(span, span_mate, sizeof span) ||
        le64_at(span + 8) != 1 || le64_at(header + 88) != 0 ||
        get(fd, receipt, sizeof receipt, 282624) != sizeof receipt ||
        get(fd, receipt_mate, sizeof receipt_mate, 286720) != sizeof receipt_mate ||
        memcmp(receipt, receipt_mate, sizeof receipt)) return 0;
    if (unlink(arm)) return 0;
    uint64_t epoch = le64_at(span + 8);
    FILE *observed = fopen("/checkpoint-omission-observed", "wx");
    if (!observed || fprintf(observed, "%llu %llu %llu\n",
            (unsigned long long)epoch, (unsigned long long)le64_at(receipt + 8),
            (unsigned long long)le64_at(header + 16)) < 0 ||
        fclose(observed)) _exit(98);
    mark("ublk-idle-checkpoint-omission-read-failed", offset, epoch);
    return 1;
}

/* Replay the immediately preceding canonical receipt copy on the test member.
 * Wait for a selected inventory to enter the live predecessor read. This
 * leaves one exact current copy for a separate cold owner, without forging
 * a selector or modifying a receipt body. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    static const char sentinel[] = "TideFS span base receipt a654";
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(43);
    ssize_t n = real(fd, buf, count, offset);
    // Both ordered and joint activation read back the just-written choice
    // only after their selecting sync, which can bypass libc's fdatasync.
    // The bounded prepare can issue fdatasync directly. Its first
    // exact witness readback follows that barrier, before either member
    // can start selecting. Match the append's birth and member here too.
    if (offset == 290816 && n == sizeof(selector_bytes) &&
        !access("/require-mirror-batch", F_OK)) {
        struct stat opened;
        if (fstat(fd, &opened) == 0 && S_ISBLK(opened.st_mode)) {
            uint64_t birth = le64_at((const unsigned char *)buf + 8);
            pthread_mutex_lock(&mirror_lock);
            for (size_t i = 0; i < 2; ++i) {
                struct mirror_prepare *prepared = &mirror_prepare[i];
                if (prepared->fd == fd && prepared->device == opened.st_rdev &&
                    prepared->birth == birth && !prepared->sync_tid)
                    prepared->sync_tid = gettid();
            }
            pthread_mutex_unlock(&mirror_lock);
        }
    }
    if (fd == selector_fd && offset == selector_offset && n == sizeof(selector_bytes)) {
        if (memcmp(buf, selector_bytes, sizeof(selector_bytes))) _exit(36);
        if (singleton_prefix_selector) {
            unsigned char peer[RAW_CHOICE_BYTES], witness[RAW_CHOICE_BYTES];
            off64_t peer_offset = 282624 + ((selector_offset - 282624) ^ 4096);
            if (real(fd, peer, sizeof(peer), peer_offset) != sizeof(peer) ||
                real(fd, witness, sizeof(witness), 290816) != sizeof(witness) ||
                memcmp(peer, selector_bytes, sizeof(peer)) ||
                memcmp(witness, selector_bytes, sizeof(witness))) _exit(35);
            mark("ublk-shared-joint-selector-readback", selector_offset, selector_generation);
            for (;;) pause();
        }
        if (named_pack_selector) {
            unsigned char peer[RAW_CHOICE_BYTES], witness[RAW_CHOICE_BYTES];
            off64_t peer_offset = 282624 + ((selector_offset - 282624) ^ 4096);
            if (real(fd, peer, sizeof(peer), peer_offset) != sizeof(peer) ||
                real(fd, witness, sizeof(witness), 290816) != sizeof(witness) ||
                memcmp(witness, selector_bytes, sizeof(witness))) _exit(35);
            if (!memcmp(peer, selector_prior, sizeof(peer)))
                mark("named-pack-first-selector-synced", selector_offset, selector_generation);
            else if (!memcmp(peer, selector_bytes, sizeof(peer)))
                mark("named-pack-joint-selectors-synced", selector_offset, selector_generation);
            else _exit(35);
            for (;;) pause();
        }
        mark("mixed-first-member-selected", selector_offset, selector_generation);
        for (;;) pause();
    }
    if (n > 0 && (size_t)n == count && (selected_metadata_fault(fd, buf, count, offset, real) ||
            fail_omission_read(fd, count, offset, real))) {
        errno = EIO;
        return -1;
    }
    if (n > 0 && release_scrub_request &&
        memmem(buf, n, "TFSVMAP1", 8))
        release_scrub_map = 1;
    // The consumer issues no I/O while armed. On the background thread,
    // fail a historical receipt header, not a readback after publication.
    if (n == 96 && gettid() != getpid() && !memcmp(buf, "VLOSREC1", 8) &&
        ((const unsigned char *)buf)[15] == 2 &&
        !memcmp((const unsigned char *)buf + 56, "TFSPRCPT", 8) &&
        !access("/fail-idle-retirement-read-once", F_OK)) {
        struct stat target, opened;
        unsigned char selected[RAW_CHOICE_BYTES];
        if (stat("/dev/vda", &target) || fstat(fd, &opened)) _exit(91);
        uint64_t birth = le64_at((const unsigned char *)buf + 16);
        if (S_ISBLK(opened.st_mode) && opened.st_rdev == target.st_rdev &&
            real(fd, selected, sizeof selected, 282624) == sizeof selected &&
            birth < le64_at(selected + 8) && unlink("/fail-idle-retirement-read-once") == 0) {
            mark("ublk-idle-retirement-read-failed", offset, birth);
            errno = EIO;
            return -1;
        }
    }
    if (fd == root_readback.fd && n > 0) {
        if (offset == root_readback.start && (size_t)n == root_readback.len) {
            ++root_readback.prefixes;
        } else if (offset < root_readback.root_end && offset + n > root_readback.root) {
            ++root_readback.extra;
        }
    }
    if (n == 88 && offset == 274432 &&
        !memcmp(buf, "TFRAWSEL", 8) && !access("/replace-inventory-receipt-selector", F_OK) &&
        !access("/inventory-prior-receipt-copy", F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(80);
        if (target.st_rdev == opened.st_rdev) {
            unsigned char span_mate[88], descriptor[80];
            uint64_t tip = le64_at((unsigned char *)buf + 16);
            if (real(fd, span_mate, sizeof span_mate, 278528) != sizeof span_mate ||
                real(fd, descriptor, sizeof descriptor, tip) != sizeof descriptor) _exit(81);
            // In an even generation the first selecting write reads back
            // this same slot. Do not inject while the mate still names its
            // predecessor. The live predecessor check reads a complete pair.
            if (!memcmp(buf, span_mate, sizeof span_mate) && le64_at(descriptor + 72) &&
                unlink("/replace-inventory-receipt-selector") == 0) {
                ssize_t (*put)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
                int (*sync)(int) = dlsym(RTLD_NEXT, "fdatasync");
                unsigned char prior[RAW_CHOICE_BYTES], current[RAW_CHOICE_BYTES], mate[RAW_CHOICE_BYTES], observed[RAW_CHOICE_BYTES];
                int saved = open("/inventory-prior-receipt-copy", O_RDONLY);
                if (saved < 0 || read(saved, prior, sizeof prior) != sizeof prior || close(saved)) _exit(85);
                if (!put || !sync || real(fd, current, sizeof current, 282624) != sizeof current ||
                    real(fd, mate, sizeof mate, 286720) != sizeof mate ||
                    memcmp(current, mate, sizeof current) ||
                    le64_at(prior) + 1 != le64_at(current) ||
                    put(fd, prior, sizeof current, 282624) != sizeof current ||
                    sync(fd) || real(fd, observed, sizeof observed, 282624) != sizeof observed ||
                    memcmp(observed, prior, sizeof observed)) _exit(82);
                mark("raw-inventory-receipt-copy-replaced", offset, le64_at((unsigned char *)buf + 8));
            }
        }
    }
    if (n >= 64 * 1024 && access("/count-span-raw", F_OK) == 0 &&
        memmem(buf, (size_t)n, sentinel, sizeof sentinel)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) == 0 && fstat(fd, &opened) == 0 &&
            S_ISBLK(opened.st_mode) && opened.st_rdev == target.st_rdev) {
            int out = open("/observed-span-raw", O_WRONLY | O_APPEND | O_CREAT, 0600);
            if (out < 0 || write(out, "1\n", 2) != 2 || close(out)) _exit(53);
        }
    }
    return n;
}

static _Thread_local int release_inventory_fd = -1;
static _Thread_local unsigned char release_inventory_first[88], release_inventory_prior[88];
static _Thread_local off64_t release_inventory_offset;
static _Thread_local const char *release_inventory_mark;

static _Thread_local int release_retire_fd = -1;
static _Thread_local off64_t release_retire_offset;
static _Thread_local unsigned char release_retire_header[96];

static _Thread_local int release_seal_fd = -1;
static _Thread_local off64_t release_seal_offset;
static _Thread_local unsigned char release_seal_selector[88], release_seal_prior[88];

static _Thread_local int mirror_inventory_fd = -1;
static _Thread_local unsigned char mirror_inventory_selector[88];
static _Thread_local off64_t mirror_inventory_offset;

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(33);
    int span = count == 88 && (offset == 274432 || offset == 278528) &&
               !memcmp(buf, "TFRAWSEL", 8);
    if (span && !access("/named-pack-inventory", F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vdc", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode) ||
            target.st_rdev != opened.st_rdev) _exit(68);
        unsigned char prior[88], other[88], descriptor[80];
        off64_t peer = 274432 + ((offset - 274432) ^ 4096);
        uint64_t tip = le64_at((const unsigned char *)buf + 16);
        uint64_t generation = le64_at((const unsigned char *)buf + 8);
        if (pread(fd, prior, sizeof prior, offset) != sizeof prior ||
            pread(fd, other, sizeof other, peer) != sizeof other ||
            memcmp(prior, other, sizeof prior) || memcmp(prior, "TFRAWSEL", 8) ||
            le64_at(prior + 8) != generation - 1 ||
            pread(fd, descriptor, sizeof descriptor, tip) != sizeof descriptor ||
            memcmp(descriptor, "TFRAWDES", 8) || le64_at(descriptor + 8) != generation ||
            le64_at(descriptor + 72) == 0) _exit(68);
        if (!access("/cut-before-selection", F_OK)) {
            mark("named-pack-before-first-inventory", offset, generation);
            for (;;) pause();
        }
        release_inventory_fd = fd;
        release_inventory_offset = offset;
        release_inventory_mark = "named-pack-first-inventory-synced";
        memcpy(release_inventory_prior, other, sizeof other);
        memcpy(release_inventory_first, buf, count);
    }
    if (span && !access("/sustained-inventory-cut", F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode)) _exit(68);
        uint64_t tip = le64_at((const unsigned char *)buf + 16);
        uint64_t generation = le64_at((const unsigned char *)buf + 8);
        unsigned char descriptor[80];
        if (pread(fd, descriptor, sizeof descriptor, tip) != sizeof descriptor ||
            memcmp(descriptor, "TFRAWDES", 8) || le64_at(descriptor + 8) != generation) _exit(68);
        if (le64_at(descriptor + 72) != 0) {
            unsigned char prior[88], other[88];
            off64_t peer = 274432 + ((offset - 274432) ^ 4096);
            if (target.st_rdev != opened.st_rdev ||
                pread(fd, prior, sizeof prior, offset) != sizeof prior ||
                pread(fd, other, sizeof other, peer) != sizeof other ||
                memcmp(prior, other, sizeof prior) || memcmp(prior, "TFRAWSEL", 8) ||
                le64_at(prior + 8) != generation - 1) _exit(68);
            if (!access("/cut-before-selection", F_OK)) {
                mark("sustained-before-inventory", offset, generation);
                for (;;) pause();
            }
            release_inventory_fd = fd;
            release_inventory_offset = offset;
            release_inventory_mark = "sustained-first-inventory-synced";
            memcpy(release_inventory_prior, other, sizeof other);
            memcpy(release_inventory_first, buf, count);
        }
    }
    if (span && le64_at((const unsigned char *)buf + 8) == 3 && offset == 278528 &&
        (!access("/cut-release-before-inventory", F_OK) ||
         !access("/cut-release-first-inventory", F_OK))) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode) ||
            target.st_rdev != opened.st_rdev) _exit(68);
        unsigned char prior[88], other[88], descriptor[80];
        uint64_t tip = le64_at((const unsigned char *)buf + 16);
        if (pread(fd, prior, sizeof prior, offset) != sizeof prior ||
            pread(fd, other, sizeof other, 274432) != sizeof other ||
            memcmp(prior, other, sizeof prior) || memcmp(prior, "TFRAWSEL", 8) ||
            le64_at(prior + 8) != 2 || pread(fd, descriptor, sizeof descriptor, tip) != sizeof descriptor ||
            memcmp(descriptor, "TFRAWDES", 8) || le64_at(descriptor + 8) != 3 ||
            le64_at(descriptor + 72) == 0) _exit(68);
        if (!access("/cut-release-before-inventory", F_OK)) {
            mark("release-before-inventory", offset, 3);
            for (;;) pause();
        }
        release_inventory_fd = fd;
        release_inventory_offset = offset;
        memcpy(release_inventory_prior, other, sizeof other);
        memcpy(release_inventory_first, buf, count);
    }
    if (span && offset == 278528 && le64_at((const unsigned char *)buf + 8) == 3 &&
        (!access("/cut-release-before-seal", F_OK) ||
         !access("/cut-release-first-seal", F_OK))) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode)) _exit(68);
        if (target.st_rdev == opened.st_rdev) {
            unsigned char prior[88], other[88], descriptor[80];
            uint64_t tip = le64_at((const unsigned char *)buf + 16);
            if (pread(fd, prior, sizeof prior, offset) != sizeof prior ||
                pread(fd, other, sizeof other, 274432) != sizeof other ||
                memcmp(prior, other, sizeof prior) || memcmp(prior, "TFRAWSEL", 8) ||
                le64_at(prior + 8) != 2 || pread(fd, descriptor, sizeof descriptor, tip) != sizeof descriptor ||
                memcmp(descriptor, "TFRAWDES", 8) || le64_at(descriptor + 8) != 3 ||
                le64_at(descriptor + 72) != 0) _exit(68);
            if (!access("/cut-release-before-seal", F_OK)) {
                mark("release-before-seal", offset, 3);
                for (;;) pause();
            }
            release_seal_fd = fd;
            release_seal_offset = offset;
            memcpy(release_seal_selector, buf, count);
            memcpy(release_seal_prior, other, sizeof other);
        }
    }
    if (span && !access("/mirror-inventory-cut-armed", F_OK)) {
        uint64_t generation = le64_at((const unsigned char *)buf + 8);
        uint64_t tip = le64_at((const unsigned char *)buf + 16);
        if (offset != 274432 + (off64_t)(generation & 1) * 4096) {
            unsigned char descriptor[80];
            if (pread(fd, descriptor, sizeof descriptor, tip) != sizeof descriptor ||
                memcmp(descriptor, "TFRAWDES", 8) || le64_at(descriptor + 8) != generation)
                _exit(92);
            if (le64_at(descriptor + 72) != 0) {
                mirror_inventory_fd = fd;
                mirror_inventory_offset = offset;
                memcpy(mirror_inventory_selector, buf, count);
            }
        }
    }
    int receipt = count == RAW_CHOICE_BYTES && (offset == 282624 || offset == 286720);
    off64_t base = span ? 274432 : 282624;
    const char *repair_fault = span ? "/lose-span-repair-survivor" : "/lose-receipt-repair-survivor";
    int repair = 0;
    if ((span || receipt) && !access(repair_fault, F_OK)) {
        ssize_t (*get)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
        struct stat target, opened;
        unsigned char before[RAW_CHOICE_BYTES], survivor[RAW_CHOICE_BYTES], erased[RAW_CHOICE_BYTES] = {0};
        off64_t other = base + ((offset - base) ^ 4096);
        if (!get || stat("/dev/vda", &target) || fstat(fd, &opened) ||
            !S_ISBLK(opened.st_mode)) _exit(91);
        if (opened.st_rdev == target.st_rdev &&
            get(fd, before, count, offset) == (ssize_t)count &&
            get(fd, survivor, count, other) == (ssize_t)count &&
            !memcmp(before, erased, count) && !memcmp(survivor, buf, count))
            repair = 1;
    }
    if (count == RAW_CHOICE_BYTES && (offset == 282624 || offset == 286720) &&
        !access("/replace-inventory-receipt-selector", F_OK)) {
        struct stat target, opened;
        uint64_t generation = le64_at(buf);
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(83);
        if (target.st_rdev == opened.st_rdev &&
            offset == 282624 + (off64_t)(generation & 1) * 4096) {
            ssize_t (*get)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
            unsigned char prior[RAW_CHOICE_BYTES];
            if (!get || get(fd, prior, sizeof prior, offset) != sizeof prior ||
                le64_at(prior) + 1 != generation) _exit(84);
            int saved = open("/inventory-prior-receipt-copy", O_WRONLY | O_CREAT | O_TRUNC, 0600);
            if (saved < 0 || write(saved, prior, sizeof prior) != sizeof prior || close(saved)) _exit(85);
        }
    }
    // Fail the first selecting write of a real inventory, not serial span
    // rotation or receipt selection. The staged descriptor is already durable.
    if (count == 88 && (offset == 274432 || offset == 278528) &&
        !memcmp(buf, "TFRAWSEL", 8) && access("/fail-raw-inventory-selector", F_OK) == 0) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(75);
        if (opened.st_rdev == target.st_rdev) {
            uint64_t generation = le64_at((const unsigned char *)buf + 8);
            uint64_t tip = le64_at((const unsigned char *)buf + 16);
            unsigned char descriptor[80];
            if (pread(fd, descriptor, sizeof(descriptor), tip) != sizeof(descriptor) ||
                memcmp(descriptor, "TFRAWDES", 8) || le64_at(descriptor + 8) != generation)
                _exit(76);
            if (le64_at(descriptor + 72) != 0 && unlink("/fail-raw-inventory-selector") == 0) {
                if (offset != 274432 + (off64_t)(generation & 1) * 4096) _exit(77);
                mark("raw-inventory-selector-injected", offset, generation);
                errno = EIO;
                return -1;
            }
        }
    }
    if (receipt && (ordinary_fuse_before_selector() || ordinary_fuse_receipt_observe()) &&
        !access("/arm", F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(35);
        if (opened.st_rdev == target.st_rdev) {
            unsigned char here[RAW_CHOICE_BYTES], peer[RAW_CHOICE_BYTES], witness[RAW_CHOICE_BYTES];
            off64_t peer_offset = 282624 + ((offset - 282624) ^ 4096);
            uint64_t generation = le64_at(buf);
            if (!generation || !shared_prepare || fd != root_fd ||
                !root_readback.receipt_birth || le64_at((const unsigned char *)buf + 8) != root_readback.receipt_birth ||
                offset != 282624 + (off64_t)(generation & 1) * 4096 ||
                pread(fd, here, sizeof(here), offset) != sizeof(here) ||
                pread(fd, peer, sizeof(peer), peer_offset) != sizeof(peer) ||
                pread(fd, witness, sizeof(witness), 290816) != sizeof(witness) ||
                memcmp(here, peer, sizeof(here)) || le64_at(here) != generation - 1 ||
                memcmp(witness, buf, sizeof(witness))) _exit(35);
            if (ordinary_fuse_receipt_observe()) {
                // Record the exact prepared receipt before selection. In the
                // acknowledged arm let this write proceed; userspace records
                // its separate fsync and readback before the host cuts power.
                if (unlink("/fuse-receipt-observe") || unlink("/arm")) _exit(35);
                mark("fuse-prepared-receipt", receipt_offset, generation);
                if (!ordinary_fuse_before_selector()) return real(fd, buf, count, offset);
            } else {
                mark("fuse-before-first-selector", offset, generation);
            }
            for (;;) pause();
        }
    }
    if (receipt && !access("/ublk-witness-before-second", F_OK) && !access("/arm", F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(35);
        if (opened.st_rdev == target.st_rdev) {
            unsigned char here[RAW_CHOICE_BYTES], peer[RAW_CHOICE_BYTES], witness[RAW_CHOICE_BYTES];
            off64_t peer_offset = 282624 + ((offset - 282624) ^ 4096);
            uint64_t generation = le64_at(buf);
            const unsigned char *choice = buf;
            if (!generation || !le64_at(choice + 8) ||
                pread(fd, here, sizeof(here), offset) != sizeof(here) ||
                pread(fd, peer, sizeof(peer), peer_offset) != sizeof(peer) ||
                pread(fd, witness, sizeof(witness), 290816) != sizeof(witness) ||
                memcmp(witness, choice, sizeof(witness))) _exit(35);
            off64_t first = 282624 + (off64_t)(generation & 1) * 4096;
            if (offset == first) {
                if (selector_fd != -1 || le64_at(here) != generation - 1 ||
                    memcmp(here, peer, sizeof(here))) _exit(35);
                selector_fd = fd;
                selector_offset = offset;
                memcpy(selector_prior, here, sizeof(here));
                memcpy(selector_bytes, choice, sizeof(selector_bytes));
            } else {
                // No injected barrier: stop the actual second write and let
                // the host verify which exact bytes survive the abrupt cut.
                if (fd != selector_fd || peer_offset != selector_offset ||
                    memcmp(here, selector_prior, sizeof(here)) ||
                    memcmp(peer, selector_bytes, sizeof(peer)) ||
                    memcmp(choice, selector_bytes, sizeof(selector_bytes))) _exit(35);
                mark("ublk-witness-before-second-selector", offset, generation);
                for (;;) pause();
            }
        }
        return real(fd, buf, count, offset);
    }
    if (count == sizeof(selector_bytes) && (offset == 282624 || offset == 286720) &&
        access("/cut-selector", F_OK) == 0 && access("/arm", F_OK) == 0) {
        struct stat target, opened;
        int named_pack = access("/named-pack-selector", F_OK) == 0;
        const char *member = named_pack
            ? (access("/coalesce-selector", F_OK) == 0 ? "/dev/vda1" : "/dev/vdc")
            : (!access("/cut-rebuild-candidate-selector", F_OK) ? "/dev/vdb" : "/dev/vda");
        if (stat(member, &target) ||
            fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(34);
        if (opened.st_rdev != target.st_rdev && access("/hold-peer-selection", F_OK) == 0) {
            struct stat peer;
            if (stat("/dev/vdb", &peer) || opened.st_rdev != peer.st_rdev) _exit(34);
            // B must not mask a broken witness on A by selecting independently.
            for (;;) pause();
        }
        if (opened.st_rdev == target.st_rdev) {
            uint64_t birth;
            memcpy(&selector_generation, buf, sizeof(selector_generation));
            memcpy(&birth, (const char *)buf + 8, sizeof(birth));
            selector_generation = le64toh(selector_generation);
            // A blank replacement initializes its zero choice before its first receipt.
            if (!access("/cut-rebuild-candidate-selector", F_OK) && !selector_generation && !le64toh(birth))
                return real(fd, buf, count, offset);
            if (!selector_generation || !le64toh(birth)) _exit(35);
            if (named_pack && selector_fd < 0) {
                unsigned char peer[RAW_CHOICE_BYTES], witness[RAW_CHOICE_BYTES];
                off64_t peer_offset = 282624 + ((offset - 282624) ^ 4096);
                if (pread(fd, selector_prior, sizeof(selector_prior), offset) != sizeof(selector_prior) ||
                    pread(fd, peer, sizeof(peer), peer_offset) != sizeof(peer) ||
                    pread(fd, witness, sizeof(witness), 290816) != sizeof(witness) ||
                    memcmp(selector_prior, peer, sizeof(peer)) ||
                    le64_at(selector_prior) >= selector_generation ||
                    memcmp(witness, buf, sizeof(witness))) _exit(35);
                if (!access("/cut-before-selection", F_OK)) {
                    mark("named-pack-before-first-selector", offset, selector_generation);
                    for (;;) pause();
                }
                named_pack_selector = 1;
            } else if (named_pack && named_pack_selector) {
                // Preserve the first write's offset across a joint write.
                if (count != (size_t)sizeof(selector_bytes) || offset == selector_offset ||
                    memcmp(buf, selector_bytes, count)) _exit(35);
                return real(fd, buf, count, offset);
            }
            if (access("/ordinary-ublk-prefix", F_OK) == 0) {
                unsigned char peer[RAW_CHOICE_BYTES], witness[RAW_CHOICE_BYTES];
                off64_t peer_offset = 282624 + ((offset - 282624) ^ 4096);
                ssize_t (*get)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
                if (!get || fd != root_readback.fd || le64toh(birth) != root_readback.receipt_birth ||
                    root_readback.prefixes != 1 || root_readback.extra) _exit(87);
                if (get(fd, peer, sizeof(peer), peer_offset) != sizeof(peer) ||
                    get(fd, witness, sizeof(witness), 290816) != sizeof(witness) ||
                    memcmp(witness, buf, sizeof(witness))) _exit(35);
                if (selector_fd != -1) {
                    unsigned char prior[RAW_CHOICE_BYTES];
                    if (fd != selector_fd || offset == selector_offset ||
                        memcmp(selector_bytes, buf, count) || memcmp(peer, buf, sizeof(peer)) ||
                        get(fd, prior, sizeof(prior), offset) != sizeof(prior) ||
                        memcmp(prior, selector_prior, sizeof(prior))) _exit(35);
                    if (!access("/ublk-prefix-before-second", F_OK)) {
                        mark("ublk-shared-before-second-selector", offset, selector_generation);
                        for (;;) pause();
                    }
                    return real(fd, buf, count, offset);
                }
                if (get(fd, selector_prior, sizeof(selector_prior), offset) != sizeof(selector_prior) ||
                    memcmp(selector_prior, peer, sizeof(peer)) ||
                    le64_at(selector_prior) + 1 != selector_generation) _exit(35);
                mark("ublk-prepared-root-read-once", root_readback.root, root_readback.prefixes);
                if (!access("/ublk-prefix-before-first", F_OK)) {
                    mark("ublk-shared-before-first-selector", offset, selector_generation);
                    for (;;) pause();
                }
                singleton_prefix_selector = 1;
            }
            if (access("/require-mirror-batch", F_OK) == 0 && selector_fd < 0) {
                pthread_mutex_lock(&mirror_lock);
                struct mirror_prepare left = mirror_prepare[0], right = mirror_prepare[1];
                pthread_mutex_unlock(&mirror_lock);
                if (left.fd != fd || left.device != opened.st_rdev || left.birth != le64toh(birth) ||
                    !left.sync_tid || !right.sync_tid || !left.generation ||
                    left.generation != right.generation)
                    _exit(74);
                mark("mixed-mirror-both-pairs-synced", offset, left.generation);
                mark(left.sync_tid == right.sync_tid ? "mixed-mirror-one-prepare-thread" :
                     "mixed-mirror-two-prepare-threads", left.sync_tid, (uint64_t)right.sync_tid);
            }
            if (access("/cut-before-selection", F_OK) == 0) {
                mark("mixed-all-prepared-before-selector", offset, selector_generation);
                for (;;) pause();
            }
            memcpy(selector_bytes, buf, sizeof(selector_bytes));
            selector_fd = fd;
            selector_offset = offset;
        }
    }
    ssize_t n = real(fd, buf, count, offset);
    if (receipt && n == (ssize_t)sizeof(resize_choice) &&
        access("/fail-resize-selection-sync", F_OK) == 0) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(44);
        if (opened.st_rdev == target.st_rdev) {
            uint64_t generation = le64_at(buf);
            if (!generation || !le64_at((const unsigned char *)buf + 8)) _exit(45);
            if (resize_fd < 0) {
                if (offset != 282624 + (off64_t)(generation & 1) * 4096) _exit(45);
                resize_fd = fd;
                resize_first_offset = offset;
                memcpy(resize_choice, buf, sizeof(resize_choice));
            } else {
                if (resize_fd != fd || resize_pair_written || offset == resize_first_offset ||
                    memcmp(buf, resize_choice, sizeof(resize_choice))) _exit(45);
                resize_pair_written = 1;
            }
        }
    }
    if (repair && n == (ssize_t)count) {
        if (unlink(repair_fault)) _exit(92);
        lose_repair_survivor = 1;
        lose_first_fd = fd;
        lose_first_offset = base + ((offset - base) ^ 4096);
        lose_first_len = count;
        memcpy(lose_first_expected, buf, count);
    }
    const char *fault = span ? "/lose-first-span-copy" : "/lose-first-receipt-copy";
    if ((span || receipt) && n == (ssize_t)count && !access(fault, F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(88);
        uint64_t generation = le64_at((const unsigned char *)buf + (span ? 8 : 0));
        off64_t first = base + (off64_t)(generation & 1) * 4096;
        if (opened.st_rdev == target.st_rdev && offset != first) {
            if (!generation || !le64_at((const unsigned char *)buf + (span ? 16 : 8)) ||
                unlink(fault) != 0) _exit(89);
            lose_first_fd = fd;
            lose_first_offset = first;
            lose_first_len = count;
            memcpy(lose_first_expected, buf, count);
        }
    }
    const unsigned char *raw = buf;
    if (n == (ssize_t)count && count >= 224 && !memcmp(raw, "VLOSREC1", 8) &&
        raw[10] == 3 && !raw[11] && le64_at(raw + 24) == 0 &&
        !access("/cut-release-mirror-retirement", F_OK)) {
        struct stat target, opened;
        if (stat("/dev/vda", &target) || fstat(fd, &opened) || !S_ISBLK(opened.st_mode))
            _exit(68);
        if (target.st_rdev == opened.st_rdev) {
            release_retire_fd = fd;
            release_retire_offset = offset;
            memcpy(release_retire_header, raw, sizeof release_retire_header);
        }
    }
    if (n >= 0 && (size_t)n == count && access("/arm", F_OK) == 0)
        observe_checkpoint_batch(fd, buf, count, offset);
    return n;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(23);
    if (fd >= 0 && fd == release_retire_fd) {
        int rc = real(fd);
        if (rc) return rc;
        unsigned char header[sizeof release_retire_header];
        if (pread(fd, header, sizeof header, release_retire_offset) != sizeof header ||
            memcmp(header, release_retire_header, sizeof header)) _exit(68);
        mark("mirror-release-left-retirement-synced", release_retire_offset, le64_at(header + 16));
        for (;;) pause();
    }
    if (fd >= 0 && fd == release_inventory_fd) {
        unsigned char first[88], prior[88];
        off64_t peer = 274432 + ((release_inventory_offset - 274432) ^ 4096);
        int rc = real(fd);
        if (rc) return rc;
        if (pread(fd, first, sizeof first, release_inventory_offset) != sizeof first ||
            pread(fd, prior, sizeof prior, peer) != sizeof prior ||
            memcmp(first, release_inventory_first, sizeof first) ||
            memcmp(prior, release_inventory_prior, sizeof prior)) _exit(68);
        mark(release_inventory_mark ? release_inventory_mark : "release-first-inventory-synced",
             release_inventory_offset, le64_at(first + 8));
        for (;;) pause();
    }
    if (fd >= 0 && fd == release_seal_fd) {
        unsigned char first[88], prior[88];
        int rc = real(fd);
        if (rc) return rc;
        if (pread(fd, first, sizeof first, release_seal_offset) != sizeof first ||
            pread(fd, prior, sizeof prior, 274432) != sizeof prior ||
            memcmp(first, release_seal_selector, sizeof first) ||
            memcmp(prior, release_seal_prior, sizeof prior)) _exit(68);
        mark("release-first-seal-synced", release_seal_offset, 3);
        for (;;) pause();
    }
    if (fd >= 0 && fd == mirror_inventory_fd) {
        unsigned char a[88], b[88];
        int rc = real(fd);
        if (rc) return rc;
        off64_t peer = 274432 + ((mirror_inventory_offset - 274432) ^ 4096);
        if (pread(fd, a, sizeof a, mirror_inventory_offset) != sizeof a ||
            pread(fd, b, sizeof b, peer) != sizeof b ||
            memcmp(a, mirror_inventory_selector, sizeof a) || memcmp(a, b, sizeof a)) _exit(93);
        unsigned completed;
        FILE *input = fopen("/mirror-inventory-cut-request", "r");
        if (!input || fscanf(input, "%u", &completed) != 1 || fclose(input)) _exit(94);
        mark("mirror-inventory-cut", completed, le64_at(a + 8));
        for (;;) pause();
    }
    if (fd >= 0 && fd == lose_first_fd) {
        ssize_t (*get)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
        ssize_t (*put)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
        unsigned char observed[RAW_CHOICE_BYTES], erased[RAW_CHOICE_BYTES] = {0};
        size_t len = lose_first_len;
        int span = len == SPAN_CHOICE_BYTES;
        off64_t base = span ? 274432 : 282624;
        off64_t second = base + ((lose_first_offset - base) ^ 4096);
        lose_first_fd = -1;
        if (!get || !put || get(fd, observed, len, lose_first_offset) != (ssize_t)len ||
            memcmp(observed, lose_first_expected, len) ||
            (lose_repair_survivor && real(fd)) ||
            put(fd, erased, len, lose_first_offset) != (ssize_t)len || real(fd) ||
            get(fd, observed, len, lose_first_offset) != (ssize_t)len ||
            memcmp(observed, erased, len) ||
            get(fd, observed, len, second) != (ssize_t)len ||
            memcmp(observed, lose_first_expected, len)) _exit(90);
        mark(lose_repair_survivor ? (span ? "ublk-span-repair-survivor-lost-at-sync" :
                                           "ublk-receipt-repair-survivor-lost-at-sync") :
             span ? "ublk-span-first-copy-lost-at-final-sync" :
             "ublk-receipt-first-copy-lost-at-final-sync", lose_first_offset,
             le64_at(lose_first_expected + (span ? 8 : 0)));
        lose_repair_survivor = 0;
        return 0;
    }
    if (fd == resize_fd && resize_pair_written) {
        unsigned char observed[sizeof(resize_choice)];
        resize_fd = -1;
        resize_pair_written = 0;
        if (unlink("/fail-resize-selection-sync") || real(fd)) _exit(45);
        // Both normal copies and the witness must name this exact birth.
        for (off64_t offset = 282624; offset <= 290816; offset += 4096) {
            if (pread(fd, observed, sizeof(observed), offset) != sizeof(observed) ||
                memcmp(observed, resize_choice, sizeof(observed))) _exit(45);
        }
        mark("resize-selection-sync-injected", resize_first_offset, le64_at(resize_choice));
        errno = EIO;
        return -1;
    }
    if (fd >= 0 && fd == receipt_fd) {
        int cut = access("/cut-receipt", F_OK) == 0;
        if (cut) {
            // Corrupt the receipt body while leaving the record framing intact.
            // The writer never receives completion of this receipt append.
            unsigned char byte;
            if (pread(fd, &byte, 1, receipt_offset + 76) != 1) _exit(30);
            byte ^= 0x80;
            if (pwrite(fd, &byte, 1, receipt_offset + 76) != 1) _exit(31);
        }
        int rc = real(fd);
        if (rc) return rc;
        if (shared_prepare) mark("fuse-shared-prepare-durable", root_offset, root_generation);
        mark("fuse-selecting-receipt-written", receipt_offset, receipt_generation);
        shared_prepare = 0;
        receipt_fd = -1;
        root_fd = -1;
        if (cut) for (;;) pause();
        return rc;
    }
    int rc = observe_mirror_sync(real, fd);
    if (rc != 0 || fd != root_fd || access("/arm", F_OK) != 0 ||
        access("/observe-receipt", F_OK) == 0 || ordinary_fuse_before_selector() ||
        ordinary_fuse_receipt_observe()) return rc;
    unsigned char header[18];
    uint64_t generation;
    if (pread(fd, header, sizeof(header), root_offset) != sizeof(header) ||
        !is_pool_root(header, sizeof(header))) _exit(24);
    memcpy(&generation, header + 10, sizeof(generation));
    if (le64toh(generation) != root_generation) _exit(25);
    if (shared_dependencies) mark("ublk-shared-dependencies-durable", root_offset, root_generation);
    if (shared_prepare) mark("fuse-shared-prepare-durable", root_offset, root_generation);
    mark(access("/mixed-erasure", F_OK) == 0 ? "mixed-root-shard-durable" : "fuse-root-payload-durable",
         root_offset, root_generation);
    for (;;) pause();
}
