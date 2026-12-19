/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <assert.h>
#include <dlfcn.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef void *(*copy_fn)(void *, const void *, size_t);
static copy_fn libc_copy;

static void *copy_rep(void *dst, const void *src, size_t size)
{
    void *result = dst;
    __asm__ volatile("rep movsb" : "+D"(dst), "+S"(src), "+c"(size) : : "memory");
    return result;
}

static void *copy_32k(void *dst, const void *src, size_t size)
{
    unsigned char *out = dst;
    const unsigned char *in = src;
    for (size_t offset = 0; offset < size; offset += 32768) {
        size_t left = size - offset;
        libc_copy(out + offset, in + offset, left < 32768 ? left : 32768);
    }
    return dst;
}

static uint64_t ns(clockid_t clock)
{
    struct timespec value;
    assert(clock_gettime(clock, &value) == 0);
    return 1000000000 * (uint64_t)value.tv_sec + (uint64_t)value.tv_nsec;
}

int main(void)
{
    enum { files = 112, stride = 132 * 1024, iterations = 1792 };
    libc_copy = (copy_fn)dlsym(RTLD_DEFAULT, "memcpy");
    Dl_info lib;
    assert(libc_copy && dladdr((void *)libc_copy, &lib));
    fprintf(stderr, "memcpy=%s+0x%"PRIxPTR"\n", lib.dli_fname,
            (uintptr_t)libc_copy - (uintptr_t)lib.dli_fbase);
    copy_fn routine[] = {libc_copy, copy_rep, copy_32k};
    const char *names[] = {"libc", "rep", "chunks"};
    void *mapped_src = NULL, *mapped_dst = NULL;
    assert(posix_memalign(&mapped_src, 4096, files * stride) == 0);
    assert(posix_memalign(&mapped_dst, 4096, stride) == 0);
    unsigned char *src = mapped_src, *dst = mapped_dst;
    uint32_t rng = 124711;
    for (size_t i = 0; i < files * stride; i++) {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        src[i] = (unsigned char)rng;
    }
    const size_t widths[] = {4096, 131072};
    const size_t src_offsets[] = {0, 16, 48, 2032};
    const size_t dst_offsets[] = {80, 96, 112};
    puts("round,files,src_offset,dst_offset,bytes,copy,wall_ns,cpu_ns");
    for (unsigned round = 0; round < 6; round++) {
        for (size_t count = 1; count <= files; count += files - 1) {
            for (size_t si = 0; si < sizeof(src_offsets)/sizeof(*src_offsets); si++) {
                for (size_t di = 0; di < sizeof(dst_offsets)/sizeof(*dst_offsets); di++) {
                    const unsigned char *from = src + src_offsets[si];
                    unsigned char *to = dst + dst_offsets[di];
                    for (size_t wi = 0; wi < 2; wi++) {
                        size_t size = widths[wi];
                        for (unsigned j = 0; j < 3; j++) {
                            unsigned which = (j + round) % 3;
                            copy_fn f = routine[which];
                            // Verify the exact span for every placement before timing it.
                            memset(dst, 0x79, stride);
                            for (size_t i = 0; i < count; i++) {
                                const unsigned char *file = from + i * stride;
                                assert(f(to, file, size) == to);
                                assert(!memcmp(to, file, size));
                                assert(to[-1] == 0x79 && to[size] == 0x79);
                            }
                            uint64_t cpu = ns(CLOCK_THREAD_CPUTIME_ID);
                            uint64_t start = ns(CLOCK_MONOTONIC_RAW);
                            for (size_t i = 0; i < iterations; i++) {
                                const unsigned char *file = from + ((i * 13 + round) % count) * stride;
                                f(to, file, size);
                            }
                            uint64_t duration = ns(CLOCK_MONOTONIC_RAW) - start;
                            cpu = ns(CLOCK_THREAD_CPUTIME_ID) - cpu;
                            assert(!memcmp(to, from + (((iterations - 1) * 13 + round) % count) * stride, size));
                            printf("%u,%zu,%zu,%zu,%zu,%s,%"PRIu64",%"PRIu64"\n", round, count,
                                   src_offsets[si], dst_offsets[di], size, names[which], duration, cpu);
                        }
                    }
                }
            }
        }
    }
    free(src);
    free(dst);
}
