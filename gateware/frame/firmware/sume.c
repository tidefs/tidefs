// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#include "sume.h"
#include <generated/csr.h>

static enum tidefs_result transfer(void *unused, bool write, unsigned word,
                                   uint32_t data, uint32_t *reply)
{
    (void)unused;
    if (word >= 128)
        return TIDEFS_REFUSED;
    if (write)
        tidefs_mgmt_data_write(data);
    tidefs_mgmt_command_write(word | (write ? 128 : 0));
    // The slot either sees ACK/ERR or releases the bus after eight
    // cycles. An absent status is not permission to retry the write.
    for (unsigned budget = 32; budget; --budget) {
        switch (tidefs_mgmt_status_read()) {
        case 0: break;
        case 1:
            if (!write)
                *reply = tidefs_mgmt_reply_read();
            return TIDEFS_ACK;
        case 2: return TIDEFS_REFUSED;
        default: return TIDEFS_UNCERTAIN;
        }
    }
    return TIDEFS_UNCERTAIN;
}

static void enable(void *unused, bool files, bool allow)
{
    (void)unused;
    uint32_t mask = UINT32_C(1) << files;
    uint32_t enabled = tidefs_mgmt_enable_read();
    tidefs_mgmt_enable_write(allow ? enabled | mask : enabled & ~mask);
}

const struct tidefs_bus tidefs_sume_bus = {
    .transfer = transfer,
    .enable = enable,
};
