// SPDX-License-Identifier: GPL-2.0
#ifndef TIDEFS_READ_BLAKE3_H
#define TIDEFS_READ_BLAKE3_H
#include <linux/types.h>

#define TIDEFS_BLAKE3_CHUNK_LEN 1024

#ifdef CONFIG_X86_64
void tidefs_blake3_avx2_eight(const u8 *bytes, u64 counter, u32 (*out)[8]);
#endif
bool tidefs_blake3_read_leaves(const u8 *bytes, u64 counter, u32 (*out)[8]);
#endif
