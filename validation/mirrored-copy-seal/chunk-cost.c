// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Linux x86-64 glibc probe for payload-size work in the exact FUSE owner.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <link.h>
#include <stdint.h>
#include <stdlib.h>
#include <unistd.h>

extern void *__libc_malloc(size_t size);
extern void *__libc_realloc(void *ptr, size_t size);
extern void *__libc_calloc(size_t count, size_t size);
static void *(*real_copy)(void *, const void *, size_t);
static uintptr_t bias, first, span;
static const size_t payload_floor = 64 * 1024;
static int marker = -1;
static __thread int tracing;

static int executable_bias(struct dl_phdr_info *i, size_t size, void *data)
{
    (void)size; (void)data;
    if (*i->dlpi_name) return 0;
    bias = i->dlpi_addr;
    return 1;
}

static int encoder(uintptr_t pc) { return pc - bias - first < span; }

static void record(uint64_t op, uintptr_t pc, size_t size)
{
    uint64_t row[] = {op, pc - bias, size};
    int saved = errno;
    if (write(marker, row, sizeof row) != sizeof row) _exit(88);
    errno = saved;
}

static void allocation(uint64_t op, size_t size)
{
    if (marker < 0 || size < payload_floor || tracing) return;
    int saved = errno;
    tracing = 1;
    void *stack[16];
    // The Rust allocator can tail-call libc, but realloc can pass through
    // Vec reserve. Attribute either call to the actual encoder frame.
    int frames = backtrace(stack, 16);
    for (int i = 0; i < frames; ++i) {
        if (encoder((uintptr_t)stack[i])) {
            record(op, (uintptr_t)stack[i], size);
            break;
        }
    }
    tracing = 0;
    errno = saved;
}

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("TIDEFS_TEST_COST_LOG");
    const char *symbol = getenv("TIDEFS_TEST_ENCODING_RANGE");
    if (!path || !symbol || !dl_iterate_phdr(executable_bias, NULL)) _exit(80);
    char *end;
    first = strtoull(symbol, &end, 16);
    if (*end++ != ':' || !first) _exit(81);
    span = strtoull(end, &end, 16);
    if (*end || !span) _exit(82);
    real_copy = dlvsym(RTLD_NEXT, "memcpy", "GLIBC_2.14");
    if (!real_copy) _exit(83);
    void *stack[8];
    if (backtrace(stack, 8) <= 0) _exit(84);
    marker = open(path, O_WRONLY | O_APPEND | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (marker < 0) _exit(85);
}

void *malloc(size_t size)
{
    void *p = __libc_malloc(size);
    if (p) allocation('A', size);
    return p;
}
void *realloc(void *old, size_t size)
{
    void *p = __libc_realloc(old, size);
    if (p) allocation('R', size);
    return p;
}
void *calloc(size_t count, size_t size)
{
    void *p = __libc_calloc(count, size);
    if (p && count && size <= SIZE_MAX / count) allocation('Z', size * count);
    return p;
}
void *memcpy(void *dst, const void *src, size_t size)
{
    uintptr_t pc = (uintptr_t)__builtin_extract_return_addr(__builtin_return_address(0));
    // Count payload transfer calls, not allocation as a proxy for copying.
    if (marker >= 0 && size >= payload_floor && !tracing && encoder(pc)) record('C', pc, size);
    if (real_copy) return real_copy(dst, src, size);
    unsigned char *out = dst;
    const unsigned char *in = src;
    for (size_t i = 0; i < size; ++i) out[i] = in[i];
    return dst;
}
