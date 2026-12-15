// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Inspect the standard configuration capability lists; never access a BAR.
#define _POSIX_C_SOURCE 200809L
#include <fcntl.h>
#include <linux/pci_regs.h>
#include <linux/virtio_pci.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static const char *device;

static void check(bool valid, const char *why)
{
    if (!valid) {
        fprintf(stderr, "%s: %s\n", device, why);
        exit(1);
    }
}

static void read_config(int fd, unsigned at, uint8_t *out, unsigned len)
{
    check(pread(fd, out, len, at) == (ssize_t)len,
          "short PCI configuration read (run on Linux with access past the header)");
}

static uint32_t le(const uint8_t *p, unsigned bytes)
{
    uint32_t n = 0;
    for (unsigned i = 0; i < bytes; ++i)
        n |= (uint32_t)p[i] << (8 * i);
    return n;
}

static void check_bar(int dir)
{
    int fd = openat(dir, "resource", O_RDONLY);
    check(fd >= 0, "cannot open Linux PCI resource table");
    FILE *resource = fdopen(fd, "r");
    check(resource != NULL, "cannot read Linux PCI resource table");
    unsigned long long start, end, flags;
    check(fscanf(resource, "%llx %llx %llx", &start, &end, &flags) == 3,
          "missing BAR0 resource");
    fclose(resource);
    // Linux IORESOURCE_TYPE_BITS / IORESOURCE_MEM in the sysfs table.
    check((flags & 0x1f00) == 0x0200 && start && end >= start && end - start == 4095,
          "BAR0 is not an assigned 4 KiB memory resource");
}

static void check_function(const char *path, bool fs)
{
    device = path;
    int dir = open(path, O_RDONLY | O_DIRECTORY);
    check(dir >= 0, "cannot find PCI function");
    int fd = openat(dir, "config", O_RDONLY);
    check(fd >= 0, "cannot open PCI configuration");
    uint8_t header[0x40];
    read_config(fd, 0, header, sizeof header);
    check(le(header + PCI_VENDOR_ID, 2) == 0x1af4 &&
          le(header + PCI_DEVICE_ID, 2) == (fs ? 0x105a : 0x1042),
          fs ? "expected modern virtio-fs" : "expected modern virtio-blk");
    check((header[PCI_HEADER_TYPE] & 0x7f) == PCI_HEADER_TYPE_NORMAL &&
          (fs || (header[PCI_HEADER_TYPE] & 0x80)), "expected a multifunction endpoint");
    check(header[PCI_STATUS] & PCI_STATUS_CAP_LIST, "no standard PCI capability list");
    check(header[PCI_INTERRUPT_PIN] >= 1 && header[PCI_INTERRUPT_PIN] <= 4, "no INTx pin");
    check_bar(dir);
    close(dir);

    uint8_t used[256] = {0};
    unsigned found = 0;
    const unsigned offset[] = {0, 0, 0x100, 0x200, 0x300};
    const unsigned length[] = {0, 56, fs ? 8 : 4, 1, fs ? 40 : 60};
    for (unsigned at = header[PCI_CAPABILITY_LIST]; at;) {
        check(at >= 0x40 && at <= 0xfc && !(at & 3) && !used[at],
              "invalid or overlapping standard capability pointer");
        uint8_t cap[20];
        read_config(fd, at, cap, 2);
        if (cap[0] != PCI_CAP_ID_VNDR) {
            check(cap[0] && cap[0] != 0xff, "invalid standard capability ID");
            memset(used + at, 1, 2);
            at = cap[1];
            continue;
        }
        read_config(fd, at + 2, cap + 2, 2);
        const unsigned size = cap[2], type = cap[3];
        check(size >= 4 && size <= sizeof used - at, "vendor capability exceeds standard space");
        for (unsigned i = at; i < at + size; ++i) {
            check(!used[i], "overlapping standard capabilities");
            used[i] = 1;
        }
        if (type >= VIRTIO_PCI_CAP_COMMON_CFG && type <= VIRTIO_PCI_CAP_PCI_CFG) {
            const unsigned min = (type == VIRTIO_PCI_CAP_NOTIFY_CFG || type == VIRTIO_PCI_CAP_PCI_CFG) ? 20 : 16;
            check(size >= min && !(found & (1u << type)), "short or duplicate virtio capability");
            found |= 1u << type;
            // PCI_CFG contains a live access at +16. Check only its descriptor length.
            if (type != VIRTIO_PCI_CAP_PCI_CFG) {
                read_config(fd, at + 4, cap + 4, min - 4);
                unsigned bar_length = le(cap + 12, 4);
                unsigned end = type == VIRTIO_PCI_CAP_DEVICE_CFG ? 4096 : offset[type + 1];
                check(cap[4] == 0 && le(cap + 8, 4) == offset[type] &&
                      bar_length >= length[type] && bar_length <= end - offset[type],
                      "virtio capability does not fit the card BAR0 layout");
                if (type == VIRTIO_PCI_CAP_NOTIFY_CFG)
                    check(le(cap + 16, 4) == 4, "unexpected virtio notification multiplier");
            }
        }
        at = cap[1];
    }
    close(fd);
    check(found == 0x3e, "missing standard common, notify, ISR, device or PCI_CFG capability");
}

int main(int argc, char **argv)
{
    if (argc != 3) {
        fprintf(stderr, "usage: %s BLOCK_PCI_FUNCTION_DIR FILE_PCI_FUNCTION_DIR\n", argv[0]);
        return 2;
    }
    device = "PCI function pair";
    size_t n = strlen(argv[1]);
    check(n >= 2 && strlen(argv[2]) == n && !memcmp(argv[1], argv[2], n - 1) &&
          argv[1][n - 2] == '.' && argv[1][n - 1] == '0' && argv[2][n - 1] == '1',
          "supply functions .0 and .1 of the same endpoint");
    check_function(argv[1], false);
    check_function(argv[2], true);
    puts("PASSED PCI configuration preflight for virtio-blk and virtio-fs");
    return 0;
}
