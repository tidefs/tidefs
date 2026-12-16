# Both kernel carriers link the same verifier into their module.
$(basename $(obj-m))-y += read_blake3.o
$(basename $(obj-m))-$(CONFIG_X86_64) += read_blake3_avx2.o
CFLAGS_REMOVE_read_blake3_avx2.o += -mno-sse -mno-sse2 -mno-avx
ifeq ($(CONFIG_X86_64),y)
# Kernel -nostdinc omits the compiler's own intrinsic headers too.
TIDEFS_AVX2_INCLUDE ?= $(shell $(CC) -print-file-name=include)
CFLAGS_read_blake3_avx2.o += $(CC_FLAGS_FPU) -mavx2 -ffreestanding \
    -isystem $(TIDEFS_AVX2_INCLUDE)
endif
