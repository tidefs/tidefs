// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#include "provision.h"
#include "sume.h"
#include <generated/csr.h>
#include <irq.h>

// The BIOS already calibrated DDR. Use only its UART, with no console or
// debug output on the private command stream.
static int input(void *unused)
{
    (void)unused;
    while (uart_rxempty_read()) { }
    int byte = uart_rxtx_read();
    uart_ev_pending_write(2);
    return byte;
}

static bool output(void *unused, const uint8_t *bytes, unsigned count)
{
    (void)unused;
    while (count--) {
        while (uart_txfull_read()) { }
        uart_rxtx_write(*bytes++);
    }
    return true;
}

void isr(void);
void isr(void) { }

int main(void)
{
    irq_setie(0);
    uart_ev_enable_write(0);
    struct tidefs_provision service = {.bus = &tidefs_sume_bus, .read_byte = input, .reply = output};
    while (tidefs_provision_once(&service)) { }
    // There may still be an installed or live attachment. Serial failure
    // is not proof of DMA isolation or successful handback.
    for (;;) { }
}
