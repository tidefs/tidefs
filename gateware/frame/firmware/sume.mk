# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run from a scratch directory with BUILD_DIR pointing at the LiteX build.
src := $(dir $(abspath $(lastword $(MAKEFILE_LIST))))
include $(BUILD_DIR)/software/include/generated/variables.mak
include $(SOC_DIRECTORY)/software/common.mak

.PHONY: all
all: tidefs-sume-manager.bin

vpath %.c $(src)
vpath %.S $(CPU_DIRECTORY)
objects := crt0.o sume_main.o provision.o card.o sume.o

%.o: %.c
	$(compile) -Wextra -Werror

%.o: %.S
	$(assemble)

tidefs-sume-manager.elf: $(objects)
	$(CC) $(LDFLAGS) -T $(SOC_DIRECTORY)/software/demo/linker.ld -N -o $@ $^ \
	    -Wl,--gc-sections -L$(BUILD_DIR)/software/libc -lc -lgcc

tidefs-sume-manager.bin: tidefs-sume-manager.elf
	$(OBJCOPY) -O binary $< $@

-include $(objects:.o=.d)
