/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Test-only observation of the current production raw v3 wire. Never
 * derive publication authority from this parser. The product still does
 * frame, receipt and selector verification. */
enum { HEADER = 96, OVERHEAD = 224, CHOICE = 216, QUEUE_ROW = 12 + 159 + 32, ATTACHED = 12 + 65 };
static const off64_t choice_at[3] = { 282624, 286720, 290816 };
static const unsigned char zero[HEADER];
static ssize_t (*put)(int, const void *, size_t, off64_t);
static ssize_t (*get)(int, void *, size_t, off64_t);
static int (*full_sync)(int), (*data_sync)(int);
static struct stat members[2];
static const char *work, *ending;
static bool provider;
static _Atomic unsigned prepares, selects, final_syncs;

struct evidence {
    unsigned char key[32], root_digest[32], choice[CHOICE], pending[QUEUE_ROW];
    uint64_t birth, row_birth, epoch, generation, root_len;
    off64_t end;
};
static struct evidence proof[2];
static _Thread_local struct {
    int leg;
    bool synced;
    unsigned normal_writes, normal_reads;
    off64_t start;
    size_t bytes, readback;
} active = { .leg = -1 };
static _Thread_local int final_readback = -1;

static void file_path(char path[4096], const char *name)
{
    int n = snprintf(path, 4096, "%s/%s", work, name);
    if (n <= 0 || n >= 4096) _exit(70);
}

static bool exists(const char *name)
{
    char path[4096];
    file_path(path, name);
    return access(path, F_OK) == 0;
}

static void log_row(int leg, const char *phase)
{
    if (dprintf(STDERR_FILENO, "S8_SYNC %d %s\n", leg, phase) < 0) _exit(71);
}

__attribute__((constructor)) static void setup(void)
{
    const char *left = getenv("S8_FAULT_MEMBER"), *right = getenv("S8_MIRROR_MEMBER");
    const char *role = getenv("S8_SYNC_ROLE");
    work = getenv("S8_WORK");
    ending = getenv("S8_SYNC_END");
    put = dlsym(RTLD_NEXT, "pwrite64");
    get = dlsym(RTLD_NEXT, "pread64");
    full_sync = dlsym(RTLD_NEXT, "fsync");
    data_sync = dlsym(RTLD_NEXT, "fdatasync");
    if (!work || !ending || !role || !left || !right || !put || !get || !full_sync || !data_sync ||
        stat(left, &members[0]) || stat(right, &members[1]) ||
        !(S_ISREG(members[0].st_mode) || S_ISBLK(members[0].st_mode)) ||
        (members[0].st_mode & S_IFMT) != (members[1].st_mode & S_IFMT) ||
        (S_ISBLK(members[0].st_mode) && members[0].st_rdev == members[1].st_rdev) ||
        (members[0].st_dev == members[1].st_dev && members[0].st_ino == members[1].st_ino)) _exit(72);
    provider = !strcmp(role, "provider");
    if ((!provider && strcmp(role, "owner")) ||
        (strcmp(ending, "ok") && strcmp(ending, "error") && strcmp(ending, "cut"))) _exit(72);
}

static int member_leg(int fd)
{
    struct stat s;
    int saved = errno, leg = -1;
    if (!fstat(fd, &s)) {
        for (int i = 0; i < 2; i++)
            if (s.st_dev == members[i].st_dev && s.st_ino == members[i].st_ino &&
                s.st_rdev == members[i].st_rdev && (s.st_mode & S_IFMT) == (members[i].st_mode & S_IFMT)) leg = i;
    }
    errno = saved;
    return leg;
}

static uint64_t le64(const unsigned char *p)
{
    uint64_t n = 0;
    for (unsigned i = 0; i < 8; i++) n |= (uint64_t)p[i] << (8 * i);
    return n;
}

static bool plain_put(const unsigned char *p)
{
    return !memcmp(p, "VLOSREC1", 8) && p[8] == 3 && p[9] == 0 && p[10] == 1 &&
        p[11] == 0 && p[12] == HEADER && p[13] == 0 && p[14] == 0;
}

static bool prepare_image(const unsigned char *p, size_t count, struct evidence *row)
{
    size_t at = 0;
    uint64_t canonical = 0;
    bool pending = false;
    while (at < count) {
        const unsigned char *h = p + at;
        size_t left = count - at;
        if (left == HEADER) return pending && !memcmp(h, zero, HEADER);
        if (left < OVERHEAD || !plain_put(h) || pending) return false;
        uint64_t n = le64(h + 24);
        if (n > left - OVERHEAD) return false;
        if (h[15] == 2 && !memcmp(h + 56, "TFSPRCPT", 8)) {
            const unsigned char *receipt = h + HEADER;
            if (n < 106 || (memcmp(receipt, "TFSPRC2\0", 8) && memcmp(receipt, "TFSPRC3\0", 8))) return false;
            canonical = le64(h + 16);
            row->epoch = le64(receipt + 40);
            row->generation = le64(receipt + 48);
            row->root_len = le64(receipt + 60);
            memcpy(row->root_digest, receipt + 72, sizeof row->root_digest);
        }
        else if (canonical) {
            const unsigned char *body = h + HEADER;
            if (h[15] != 0 || memcmp(h + 56, "TFSRQE1\0", 8) ||
                le64(h + 16) != canonical + 1 || n != QUEUE_ROW ||
                memcmp(body, "DRCL", 4) || le64(body + 4) != ((UINT64_C(1) << 32) | 2) ||
                body[ATTACHED] || !row->generation || le64(body + 12 + 48) != row->generation ||
                le64(body + 12 + 57) != row->generation) return false;
            row->birth = canonical;
            row->row_birth = canonical + 1;
            memcpy(row->key, h + 56, sizeof row->key);
            memcpy(row->pending, h + HEADER, (size_t)n);
            pending = true;
        }
        at += OVERHEAD + (size_t)n;
    }
    return false;
}

static void save_proof(int leg)
{
    char path[4096];
    file_path(path, leg ? "selected-right" : "selected-left");
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0 || write(fd, &proof[leg], sizeof proof[leg]) != (ssize_t)sizeof proof[leg] || close(fd)) _exit(73);
}

static bool load_proof(int leg, struct evidence *row)
{
    char path[4096];
    file_path(path, leg ? "selected-right" : "selected-left");
    int fd = open(path, O_RDONLY | O_CLOEXEC);
    if (fd < 0) return false;
    if (read(fd, row, sizeof *row) != (ssize_t)sizeof *row || close(fd)) _exit(73);
    return true;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    int leg = member_leg(fd);
    if (!provider || leg < 0 || !exists("armed")) return put(fd, buf, count, offset);
    struct evidence row = {0};
    if (count > HEADER && count <= 256 * 1024 + HEADER && prepare_image(buf, count, &row)) {
        if (active.leg != -1 || atomic_load(&prepares) != (unsigned)leg || proof[leg].birth) _exit(74);
        row.end = offset + (off64_t)count - HEADER;
        /* The witness is written first in the provider prepare. Bind its
         * exact bytes and selected birth before admitting either selector. */
        if (get(fd, row.choice, CHOICE, choice_at[2]) != CHOICE || le64(row.choice + 8) != row.birth) _exit(74);
        proof[leg] = row;
        active.leg = leg;
        active.synced = false;
        active.start = offset;
        active.bytes = count;
        active.readback = 0;
        log_row(leg, "prepare-write");
    } else if (count == CHOICE && (offset == choice_at[0] || offset == choice_at[1]) && proof[leg].birth) {
        if (atomic_load(&prepares) != 2 || atomic_load(&selects) != (unsigned)leg || active.leg != -1 ||
            active.normal_writes >= 2 || memcmp(buf, proof[leg].choice, CHOICE)) _exit(74);
        unsigned first = (unsigned)(le64(proof[leg].choice) & 1);
        if (offset != choice_at[first ^ active.normal_writes]) _exit(74);
        active.normal_writes++;
    }
    return put(fd, buf, count, offset);
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t actual = get(fd, buf, count, offset);
    int leg = member_leg(fd);
    if (!provider || leg < 0 || actual < 0 || (size_t)actual != count) return actual;
    if (leg == final_readback && offset == proof[leg].end && count == OVERHEAD + QUEUE_ROW + HEADER) {
        if (memcmp((const unsigned char *)buf + count - HEADER, zero, HEADER)) _exit(75);
        final_readback = -1;
        log_row(leg, "handoff-readback");
    }
    if (active.synced && active.leg == leg && offset == active.start + (off64_t)active.readback) {
        if (!count || count > active.bytes - active.readback) _exit(75);
        active.readback += count;
        if (active.readback == active.bytes) {
            atomic_fetch_add(&prepares, 1);
            active.leg = -1;
            active.synced = false;
            log_row(leg, "prepare-readback");
        }
    } else if (active.normal_writes == 2 && active.synced && count == CHOICE) {
        for (unsigned i = 0; i < 3; i++) if (offset == choice_at[i]) {
            if (memcmp(buf, proof[leg].choice, CHOICE)) _exit(75);
            active.normal_reads |= 1U << i;
        }
        if (active.normal_reads == 7) {
            save_proof(leg);
            log_row(leg, "select-readback");
            atomic_fetch_add(&selects, 1);
            active.normal_reads = active.normal_writes = 0;
            active.synced = false;
        }
    }
    return actual;
}

int fdatasync(int fd)
{
    int rc = data_sync(fd);
    int leg = member_leg(fd);
    if (provider && leg >= 0 && (active.leg == leg || active.normal_writes)) {
        if (rc || active.synced) _exit(76);
        active.synced = true;
        log_row(leg, active.leg == leg ? "prepare-sync" : "select-sync");
    }
    return rc;
}

static bool attachment(int fd, const struct evidence *row)
{
    unsigned char h[HEADER], body[QUEUE_ROW], choice[CHOICE];
    if (get(fd, h, HEADER, row->end) != HEADER || !plain_put(h) || h[15] ||
        memcmp(h + 56, row->key, sizeof row->key) || le64(h + 16) != row->row_birth + 1 ||
        le64(h + 24) != QUEUE_ROW) return false;
    const unsigned char *receipt = body + ATTACHED + 1;
    if (get(fd, body, QUEUE_ROW, row->end + HEADER) != QUEUE_ROW ||
        memcmp(body, row->pending, ATTACHED) || body[ATTACHED] != 1 ||
        memcmp(receipt, row->pending + 12, 32) || le64(receipt + 32) != row->epoch ||
        le64(receipt + 40) != row->generation || le64(receipt + 51) != row->root_len ||
        memcmp(receipt + 59, row->root_digest, sizeof row->root_digest) || receipt[91] != 2 || receipt[92]) _exit(77);
    for (int i = 0; i < 3; i++)
        if (get(fd, choice, CHOICE, choice_at[i]) != CHOICE || memcmp(choice, row->choice, CHOICE)) _exit(77);
    return true;
}

static void hold_final(void)
{
    char path[4096];
    file_path(path, "arrived");
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (fd < 0 || close(fd)) _exit(78);
    for (unsigned i = 0; i < 2000; i++) {
        if (exists("release")) return;
        usleep(10000);
    }
    _exit(78);
}

int fsync(int fd)
{
    int leg = member_leg(fd);
    struct evidence row;
    if (leg < 0 || !exists("armed") || atomic_load(&final_syncs) >= 2 ||
        !exists("selected-left") || !exists("selected-right") || !load_proof(leg, &row) ||
        !attachment(fd, &row)) return full_sync(fd);
    if (!provider) {
        log_row(leg, "unexpected-owner-handoff");
        _exit(79);
    }
    if (atomic_fetch_add(&final_syncs, 1) != (unsigned)leg) _exit(79);
    log_row(leg, "attachment-written");
    if (leg == 1) {
        log_row(leg, "handoff-held");
        hold_final();
        if (strcmp(ending, "ok")) {
            log_row(leg, !strcmp(ending, "cut") ? "handoff-abandoned" : "handoff-eio");
            errno = EIO;
            return -1;
        }
    }
    int rc = full_sync(fd);
    if (rc) _exit(79);
    log_row(leg, "handoff-sync");
    final_readback = leg;
    return rc;
}
