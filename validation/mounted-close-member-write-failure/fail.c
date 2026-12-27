/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static ssize_t (*real_pread64)(int, void *, size_t, off64_t);
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);
static struct stat member;
static struct stat mate;
static bool mirrored;
static int target_leg;
static _Atomic unsigned next_leg, verified_legs;
static _Thread_local struct {
    int leg;
    off64_t start;
    size_t length, readback;
    bool synced, damaged_stop;
} flight = { .leg = -1 };
enum fault_mode { WRITE_ERROR, BARRIER_ERROR, TAIL_ERROR, COMPLETE_CUT, TORN_CUT,
                  HOLD_CLOSE, HOLD_SYNC, HOLD_SYNC_FAIL, HOLD_FAIL, POST_SYNC_ERROR, HALF_CUT,
                  RENAME_PROVIDER };
static _Atomic enum fault_mode mode;
static const unsigned char replay_stop[96];
static _Thread_local off64_t append_start;
static _Thread_local size_t append_length;
static _Thread_local bool changed_stop;
enum fault_state { WAITING, APPENDED, INJECTED };
static _Atomic enum fault_state state;
static const char *arrived, *release_path;
static const char marker[] = "s8-raw-member-fail-this-one-append-only";
enum { RAW_HEADER = 96, RAW_OVERHEAD = 224, CHOICE_LEN = 216 };
static const off64_t choice_at[3] = {282624, 286720, 290816};
static const char *rename_spec, *rename_tail_arrived, *rename_tail_release;
static bool receipt_fault;
static uint64_t cleanup_generation;
static _Atomic bool cleanup_observed;
static _Atomic bool rename_faulted;
static off64_t posted_marker_at = -1;
static bool posted_marker_synced;
/* A barrier port is ordered, but its next request can use another worker. */
static pthread_mutex_t rename_lock = PTHREAD_MUTEX_INITIALIZER;
static struct {
    off64_t root, receipt, end;
    uint64_t birth;
    unsigned normals;
    unsigned char choice[CHOICE_LEN];
    bool prepare, prepared, selected;
} rename_flight;

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("S8_FAULT_MEMBER");
    const char *stage = getenv("S8_FAULT_STAGE");
    const char *other = getenv("S8_MIRROR_MEMBER");
    const char *leg = getenv("S8_MIRROR_TARGET");
    arrived = getenv("S8_ARRIVED");
    release_path = getenv("S8_RELEASE");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    real_pread64 = dlsym(RTLD_NEXT, "pread64");
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    if (!arrived || !release_path || !real_pwrite64 || !real_pread64 || !real_fsync || !real_fdatasync || !path || !stage ||
        stat(path, &member) || !(S_ISREG(member.st_mode) || (other && S_ISBLK(member.st_mode))))
        _exit(80);
    if (other || leg) {
        if (!other || !leg || (strcmp(leg, "0") && strcmp(leg, "1")) ||
            stat(other, &mate) || (member.st_mode & S_IFMT) != (mate.st_mode & S_IFMT) ||
            (S_ISBLK(member.st_mode) && member.st_rdev == mate.st_rdev) ||
            (member.st_dev == mate.st_dev && member.st_ino == mate.st_ino))
            _exit(80);
        mirrored = true;
        target_leg = *leg - '0';
    }
    if (!strcmp(stage, "cleanup")) {
        const char *prior = getenv("S8_CLEANUP_PRIOR");
        if (!prior || !*prior || !(cleanup_generation = strtoull(prior, NULL, 10))) _exit(80);
        return;
    }
    if (!strcmp(stage, "write")) mode = WRITE_ERROR;
    else if (!strcmp(stage, "barrier")) mode = BARRIER_ERROR;
    else if (!strcmp(stage, "tail")) mode = TAIL_ERROR;
    else if (!strcmp(stage, "complete-cut")) mode = COMPLETE_CUT;
    else if (!strcmp(stage, "torn-cut")) mode = TORN_CUT;
    else if (!strcmp(stage, "hold-close") || !strcmp(stage, "hold-mixed")) mode = HOLD_CLOSE;
    else if (!strcmp(stage, "hold-sync") || !strcmp(stage, "sync-cut")) mode = HOLD_SYNC;
    else if (!strcmp(stage, "hold-error")) mode = HOLD_FAIL;
    else if (!strcmp(stage, "hold-sync-error")) mode = HOLD_SYNC_FAIL;
    else if (mirrored && !strcmp(stage, "after-sync")) mode = POST_SYNC_ERROR;
    else if (mirrored && target_leg == 1 && !strcmp(stage, "half-cut")) mode = HALF_CUT;
    else if (!mirrored && (!strcmp(stage, "rename-marker-error") || !strcmp(stage, "rename-receipt-cut"))) {
        mode = RENAME_PROVIDER;
        receipt_fault = !strcmp(stage, "rename-receipt-cut");
    }
    else _exit(80);
    if (mode == RENAME_PROVIDER) {
        rename_spec = getenv("S8_RENAME_SPEC");
        rename_tail_arrived = getenv("S8_RENAME_TAIL_ARRIVED");
        rename_tail_release = getenv("S8_RENAME_TAIL_RELEASE");
        if (!rename_spec || !rename_tail_arrived || !rename_tail_release) _exit(80);
    }
}

// These paths are private to the disposable test. Park the service, not
// the controller or owner. The controller checks the actual mounted call.
static void hold_at(const char *gate, const char *release)
{
    int fd = open(gate, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (fd < 0 || close(fd)) _exit(86);
    for (int i = 0; i < 2000; i++) {
        if (!access(release, F_OK)) return;
        if (errno != ENOENT) _exit(87);
        usleep(10000);
    }
    _exit(88);
}

static void hold(void) { hold_at(arrived, release_path); }

static int member_leg(int fd)
{
    struct stat target;
    int saved = errno;
    int leg = -1;
    if (!fstat(fd, &target) && (target.st_mode & S_IFMT) == (member.st_mode & S_IFMT)) {
        if (target.st_dev == member.st_dev && target.st_ino == member.st_ino && target.st_rdev == member.st_rdev)
            leg = 0;
        else if (mirrored && target.st_dev == mate.st_dev && target.st_ino == mate.st_ino && target.st_rdev == mate.st_rdev)
            leg = 1;
    }
    errno = saved;
    return leg;
}

static bool is_member(int fd) { return member_leg(fd) == 0; }

static uint64_t le64(const unsigned char *p)
{
    uint64_t n = 0;
    for (unsigned i = 0; i < 8; i++) n |= (uint64_t)p[i] << (8 * i);
    return n;
}

static bool put_header(const unsigned char *h, size_t count)
{
    static const unsigned char prefix[] = "VLOSREC1\3\0\1\0\140\0\0";
    return count >= RAW_HEADER && !memcmp(h, prefix, sizeof prefix - 1);
}

/* The canonical gather ends in the prepared receipt and zero stop. A
 * data-body seal or an arbitrary later member sync cannot open this gate. */
static void observe_rename_write(int fd, const unsigned char *buf, size_t count, off64_t offset)
{
    if (count == CHOICE_LEN && rename_flight.prepared && !rename_flight.selected &&
        (offset == choice_at[0] || offset == choice_at[1])) {
        unsigned first = (unsigned)(le64(rename_flight.choice) & 1);
        if (rename_flight.normals >= 2 || offset != choice_at[first ^ rename_flight.normals]
            || memcmp(buf, rename_flight.choice, CHOICE_LEN)) _exit(95);
        rename_flight.normals++;
        return;
    }
    if (rename_flight.prepare || rename_flight.prepared || count <= RAW_OVERHEAD || count > 256 * 1024 + RAW_HEADER)
        return;
    size_t at = 0, prev = 0;
    while (count - at > RAW_HEADER && put_header(buf + at, count - at)) {
        const unsigned char *h = buf + at;
        uint64_t len = le64(h + 24);
        if (count - at < RAW_OVERHEAD || len > count - at - RAW_OVERHEAD) return;
        size_t end = at + RAW_OVERHEAD + (size_t)len;
        if (h[15] == 2 && at > prev && !memcmp(h + 56, "TFSPRCPT", 8) &&
            le64(buf + prev + 24) >= 8 && !memcmp(buf + prev + RAW_HEADER, "TFSPOOL1", 8) &&
            count - end == RAW_HEADER && !memcmp(buf + end, replay_stop, RAW_HEADER)) {
            if (real_pread64(fd, rename_flight.choice, CHOICE_LEN, choice_at[2]) != CHOICE_LEN ||
                le64(rename_flight.choice + 8) != le64(h + 16)) _exit(95);
            rename_flight.root = offset + (off64_t)prev;
            rename_flight.receipt = offset + (off64_t)at;
            rename_flight.end = offset + (off64_t)end;
            rename_flight.birth = le64(h + 16);
            rename_flight.prepare = true;
            return;
        }
        prev = at;
        at = end;
    }
}

static bool stop_orphan_write(int fd, const unsigned char *buf, size_t count, off64_t offset)
{
    if (!rename_flight.selected || !is_member(fd) || !put_header(buf, count) || buf[15] != 0) return false;
    if (count < RAW_OVERHEAD + RAW_HEADER || le64(buf + 24) != count - RAW_OVERHEAD - RAW_HEADER ||
        memcmp(buf + count - RAW_HEADER, replay_stop, RAW_HEADER)) _exit(96);
    unsigned char keys[64];
    int spec = open(rename_spec, O_RDONLY | O_CLOEXEC);
    if (spec < 0 && errno == ENOENT) return false;
    if (spec < 0 || read(spec, keys, sizeof keys) != (ssize_t)sizeof keys || close(spec)) _exit(96);
    if (!memcmp(buf + 56, keys, 32)) {
        if (posted_marker_at != -1 || offset != rename_flight.end || le64(buf + 24) != 52) _exit(96);
    }
    if (receipt_fault && !memcmp(buf + 56, keys, 32)) {
        posted_marker_at = offset;
        return false;
    }
    if (memcmp(buf + 56, keys + (receipt_fault ? 32 : 0), 32)) return false;
    if (receipt_fault && (!posted_marker_synced || offset != posted_marker_at + RAW_OVERHEAD + 52)) _exit(96);
    if (atomic_exchange(&rename_faulted, true) || offset < 0) _exit(96);
    if (dprintf(STDERR_FILENO, "S8_RENAME provider-%s offset=%lld birth=%llu\n",
                receipt_fault ? "receipt" : "marker", (long long)offset,
                (unsigned long long)le64(buf + 16)) < 0) _exit(81);
    hold_at(rename_tail_arrived, rename_tail_release);
    // For the receipt cut, the controller kills the owner while we are
    // stopped. Quiesce without issuing the orphan receipt after its death.
    if (dprintf(STDERR_FILENO, "S8_RENAME provider-%s-eio\n", receipt_fault ? "receipt" : "marker") < 0) _exit(81);
    errno = EIO;
    return true;
}

static void mirror_log(int leg, const char *phase)
{
    if (dprintf(STDERR_FILENO, "S8_MIRROR %d %s\n", leg, phase) < 0)
        _exit(81);
}

static ssize_t mirror_append(int fd, const void *buf, size_t count, off64_t offset)
{
    int leg = member_leg(fd);
    if (leg < 0 || !memmem(buf, count, marker, sizeof marker - 1))
        return real_pwrite64(fd, buf, count, offset);
    if (count <= 4096 || memcmp((const unsigned char *)buf + count - sizeof replay_stop,
                                replay_stop, sizeof replay_stop) ||
        atomic_fetch_add(&next_leg, 1) != (unsigned)leg ||
        atomic_load(&verified_legs) != (unsigned)leg || flight.leg != -1)
        _exit(89);
    mirror_log(leg, "pwrite");
    if (leg == target_leg && mode == WRITE_ERROR) {
        mirror_log(leg, "fault-write");
        errno = ENOSPC;
        return -1;
    }
    if (leg == target_leg && mode == HALF_CUT) {
        // The primary passed real sync+readback. The mate has not touched
        // its old stop. The client must kill the owner before releasing us.
        mirror_log(leg, "half-cut");
        hold();
        errno = EIO;
        return -1;
    }
    ssize_t actual = real_pwrite64(fd, buf, count, offset);
    if (actual < 0 || (size_t)actual != count)
        _exit(90);
    flight.leg = leg;
    flight.start = offset;
    flight.length = count;
    flight.readback = 0;
    flight.synced = false;
    flight.damaged_stop = false;
    return actual;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    if (cleanup_generation) return real_pwrite64(fd, buf, count, offset);
    if (mode == RENAME_PROVIDER) {
        if (is_member(fd) && !access(rename_spec, F_OK)) {
            if (pthread_mutex_lock(&rename_lock)) _exit(95);
            bool stopped = stop_orphan_write(fd, buf, count, offset);
            if (!stopped) observe_rename_write(fd, buf, count, offset);
            if (pthread_mutex_unlock(&rename_lock)) _exit(95);
            if (stopped) { errno = EIO; return -1; }
        }
        return real_pwrite64(fd, buf, count, offset);
    }
    if (mirrored)
        return mirror_append(fd, buf, count, offset);
    bool target = atomic_load(&state) == WAITING &&
        memmem(buf, count, marker, sizeof marker - 1) && is_member(fd);
    enum fault_state expected = WAITING;
    if (target && mode == WRITE_ERROR && atomic_compare_exchange_strong(&state, &expected, INJECTED)) {
        char line[128];
        int len = snprintf(line, sizeof line, "S8_INJECTED_PWRITE64 offset=%lld count=%zu err=ENOSPC\n",
                           (long long)offset, count);
        if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
            _exit(81);
        errno = ENOSPC;
        return -1;
    }
    if (target && (mode == COMPLETE_CUT || mode == TORN_CUT) &&
        atomic_compare_exchange_strong(&state, &expected, INJECTED)) {
        // Force a specific persisted image before losing the owner. This is
        // not an emulation of the device's cache or of atomic sector writes.
        size_t length = mode == COMPLETE_CUT ? count : 4096;
        if (count <= 4096 || real_pwrite64(fd, buf, length, offset) != (ssize_t)length ||
            real_fdatasync(fd))
            _exit(82);
        char line[160];
        int len = snprintf(line, sizeof line, "S8_INJECTED_CLOSE_CUT offset=%lld wrote=%zu requested=%zu\n",
                           (long long)offset, length, count);
        if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
            _exit(81);
        // The controller kills the *Pool owner* before releasing custody.
        hold();
        errno = EIO;
        return -1;
    }
    ssize_t actual = real_pwrite64(fd, buf, count, offset);
    if (target && (mode == BARRIER_ERROR || mode == TAIL_ERROR || mode >= HOLD_CLOSE) && actual >= 0 && (size_t)actual == count &&
        atomic_compare_exchange_strong(&state, &expected, APPENDED) && mode == TAIL_ERROR) {
        if (count < sizeof replay_stop || memcmp((const unsigned char *)buf + count -
                                                  sizeof replay_stop, replay_stop, sizeof replay_stop))
            _exit(82);
        append_start = offset;
        append_length = count;
    }
    return actual;
}

static int change_stop_after_sync(int fd, int (*sync)(int))
{
    int result = sync(fd);
    if (result || !append_length)
        _exit(83);
    off64_t stop = append_start + (off64_t)(append_length - sizeof replay_stop);
    unsigned char seen[sizeof replay_stop];
    if (real_pread64(fd, seen, sizeof seen, stop) != sizeof seen ||
        memcmp(seen, replay_stop, sizeof seen))
        _exit(83);
    // Leave the stop's record magic invalid so replay cannot see a new record.
    const unsigned char changed = 0x80;
    if (real_pwrite64(fd, &changed, 1, stop + (off64_t)sizeof seen - 1) != 1 ||
        real_fdatasync(fd))
        _exit(84);
    changed_stop = true;
    if (dprintf(STDERR_FILENO, "S8_INJECTED_POST_SYNC_STOP offset=%lld\n", (long long)stop) < 0)
        _exit(81);
    return 0;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    if (cleanup_generation) return real_pread64(fd, buf, count, offset);
    ssize_t actual = real_pread64(fd, buf, count, offset);
    if (mirrored && flight.leg >= 0 && flight.synced && member_leg(fd) == flight.leg) {
        if (offset != flight.start + (off64_t)flight.readback || !count ||
            count > flight.length - flight.readback || actual < 0 || (size_t)actual != count)
            _exit(91);
        flight.readback += count;
        if (flight.readback == flight.length) {
            if (flight.damaged_stop) {
                if (((unsigned char *)buf)[count - 1] != 0x80) _exit(91);
                mirror_log(flight.leg, "fault-readback");
                flight.leg = -1;
                return actual;
            }
            if (count < sizeof replay_stop || memcmp((unsigned char *)buf + count - sizeof replay_stop,
                                                     replay_stop, sizeof replay_stop))
                _exit(91);
            mirror_log(flight.leg, "readback");
            atomic_fetch_add(&verified_legs, 1);
            flight.leg = -1;
        }
    }
    if (changed_stop && offset >= append_start && count &&
        (size_t)(offset - append_start) + count == append_length && is_member(fd)) {
        if (actual < 0 || (size_t)actual != count || ((unsigned char *)buf)[count - 1] != 0x80)
            _exit(85);
        changed_stop = false;
        if (dprintf(STDERR_FILENO, "S8_OBSERVED_POST_SYNC_RANGE\n") < 0)
            _exit(81);
    }
    return actual;
}

static int member_barrier(int fd, int (*sync)(int), const char *name)
{
    if (cleanup_generation) {
        // Observe, never fault, the cleanup import. Idle reclaim can
        // legitimately consume its selected page before FUSE startup.
        int result = sync(fd);
        if (result || cleanup_observed || !is_member(fd)) return result;
        unsigned char choice[3][CHOICE_LEN];
        for (unsigned i = 0; i < 3; i++) {
            if (real_pread64(fd, choice[i], CHOICE_LEN, choice_at[i]) != CHOICE_LEN) _exit(96);
            if (memcmp(choice[0], choice[i], CHOICE_LEN)) return result;
        }
        if (le64(choice[0]) == cleanup_generation + 1 && !atomic_exchange(&cleanup_observed, true))
            hold();
        return result;
    }
    if (mode == RENAME_PROVIDER && is_member(fd)) {
        if (pthread_mutex_lock(&rename_lock)) _exit(95);
        if (rename_flight.prepare) {
            if (strcmp(name, "fdatasync")) _exit(95);
            if (dprintf(STDERR_FILENO, "S8_RENAME prepare-held\n") < 0) _exit(81);
            hold();
            if (sync(fd)) _exit(95);
            rename_flight.prepare = false;
            rename_flight.prepared = true;
            if (pthread_mutex_unlock(&rename_lock)) _exit(95);
            return 0;
        }
        if (rename_flight.normals == 2 && !rename_flight.selected) {
            if (strcmp(name, "fsync") || sync(fd)) _exit(95);
            for (unsigned i = 0; i < 3; i++) {
                unsigned char seen[CHOICE_LEN];
                if (real_pread64(fd, seen, sizeof seen, choice_at[i]) != CHOICE_LEN ||
                    memcmp(seen, rename_flight.choice, sizeof seen)) _exit(95);
            }
            rename_flight.selected = true;
            if (dprintf(STDERR_FILENO, "S8_RENAME selected root=%lld receipt=%lld end=%lld birth=%llu\n",
                        (long long)rename_flight.root, (long long)rename_flight.receipt, (long long)rename_flight.end,
                        (unsigned long long)rename_flight.birth) < 0) _exit(81);
            if (pthread_mutex_unlock(&rename_lock)) _exit(95);
            return 0;
        }
        if (posted_marker_at >= 0 && !posted_marker_synced) {
            int rc = sync(fd);
            if (rc) _exit(96);
            unsigned char frame[RAW_OVERHEAD + 52 + RAW_HEADER];
            if (real_pread64(fd, frame, sizeof frame, posted_marker_at) != (ssize_t)sizeof frame ||
                !put_header(frame, sizeof frame) || le64(frame + 24) != 52 ||
                memcmp(frame + RAW_OVERHEAD + 52, replay_stop, RAW_HEADER)) _exit(96);
            posted_marker_synced = true;
            if (dprintf(STDERR_FILENO, "S8_RENAME provider-marker-synced offset=%lld\n", (long long)posted_marker_at) < 0) _exit(81);
            if (pthread_mutex_unlock(&rename_lock)) _exit(95);
            return 0;
        }
        if (pthread_mutex_unlock(&rename_lock)) _exit(95);
    }
    if (mode == RENAME_PROVIDER) return sync(fd);
    if (mirrored) {
        int leg = flight.leg;
        if (leg < 0 || leg != member_leg(fd))
            return sync(fd);
        if (flight.synced || strcmp(name, "fdatasync"))
            _exit(92);
        mirror_log(leg, "fdatasync-enter");
        if (leg == target_leg && mode == HOLD_CLOSE) {
            mirror_log(leg, "held");
            hold();
        }
        if (leg == target_leg && mode == BARRIER_ERROR) {
            mirror_log(leg, "fault-before-sync");
            errno = EIO;
            return -1;
        }
        if (sync(fd)) _exit(93);
        mirror_log(leg, "fdatasync-ok");
        if (leg == target_leg && mode == POST_SYNC_ERROR) {
            mirror_log(leg, "fault-after-sync");
            errno = EIO;
            return -1;
        }
        if (leg == target_leg && mode == TAIL_ERROR) {
            // Corrupt the durable stop outside its magic after the real
            // sync. The following full-image readback must see this byte.
            const unsigned char changed = 0x80;
            off64_t at = flight.start + (off64_t)flight.length - 1;
            if (real_pwrite64(fd, &changed, 1, at) != 1 || real_fdatasync(fd))
                _exit(94);
            flight.damaged_stop = true;
        }
        flight.synced = true;
        return 0;
    }
    enum fault_state expected = APPENDED;
    if ((mode == TAIL_ERROR && !append_length) ||
        atomic_load(&state) != APPENDED || !is_member(fd) ||
        !atomic_compare_exchange_strong(&state, &expected, INJECTED))
        return sync(fd);
    if (mode == TAIL_ERROR)
        return change_stop_after_sync(fd, sync);
    if (mode == HOLD_SYNC || mode == HOLD_SYNC_FAIL) {
        // First complete the exact payload seal. Only the next barrier on
        // this member may be the file's metadata preparation; check that
        // the live owner really has the selecting ticket at that instant.
        mode = mode == HOLD_SYNC ? HOLD_CLOSE : HOLD_FAIL;
        atomic_store(&state, APPENDED);
        return sync(fd);
    }
    if (mode == HOLD_CLOSE || mode == HOLD_FAIL) {
        hold();
        if (mode == HOLD_CLOSE) return sync(fd);
    }
    char line[128];
    int len = snprintf(line, sizeof line,
                       "S8_INJECTED_MEMBER_BARRIER %s after successful member append\n", name);
    if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
        _exit(81);
    errno = EIO;
    return -1;
}

int fsync(int fd) { return member_barrier(fd, real_fsync, "fsync"); }
int fdatasync(int fd) { return member_barrier(fd, real_fdatasync, "fdatasync"); }
