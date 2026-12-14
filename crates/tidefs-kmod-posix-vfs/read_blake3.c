// SPDX-License-Identifier: GPL-2.0
#include "read_blake3.h"
#ifdef CONFIG_X86_64
#include <asm/cpufeature.h>
#include <asm/fpu/api.h>
#include <asm/fpu/xstate.h>
#endif

/* One 8 KiB batch per FPU hold. No allocation, I/O or sleeping inside it. */
bool tidefs_blake3_read_leaves(const u8 *bytes, u64 counter, u32 (*out)[8])
{
#ifdef CONFIG_X86_64
	if (!boot_cpu_has(X86_FEATURE_AVX2) ||
	    !cpu_has_xfeatures(XFEATURE_MASK_SSE | XFEATURE_MASK_YMM, NULL) ||
	    !irq_fpu_usable())
		return false;

	kernel_fpu_begin();
	tidefs_blake3_avx2_eight(bytes, counter, out);
	kernel_fpu_end();
	return true;
#else
	return false;
#endif
}
