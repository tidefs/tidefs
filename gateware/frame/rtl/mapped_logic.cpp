// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One compiled logic partition per vvp image. RAMs stay in UNISIM.
#include "Vmapped_logic.h"
#include <vpi_user.h>
#include <cstring>
#include <iterator>

static PLI_INT32 evaluate(PLI_BYTE8 *) {
    static Vmapped_logic logic;
    auto args = vpi_iterate(vpiArgument, vpi_handle(vpiSysTfCall, nullptr));
    auto sample = vpi_scan(args);
    auto result = vpi_scan(args);
    vpi_free_object(args);

    // Both simulators store the low 32-bit word first on this host.
    static_assert(__BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__);
    uint32_t in[sizeof(logic.sample) / 4], out[sizeof(logic.drive) / 4];
    if ((vpi_get(vpiSize, sample) + 31) / 32 != std::size(in) ||
        (vpi_get(vpiSize, result) + 31) / 32 != std::size(out)) {
        vpi_printf("Wrong mapped logic interface\n");
        vpi_control(vpiFinish, 1);
        return 0;
    }
    s_vpi_value value{};
    value.format = vpiVectorVal;
    vpi_get_value(sample, &value);
    for (size_t i = 0; i < std::size(in); ++i) {
        auto word = value.value.vector[i];
        in[i] = word.aval & ~word.bval;  // X and Z become zero at this boundary.
    }
    std::memcpy(&logic.sample, in, sizeof(in));
    logic.eval();
    std::memcpy(out, &logic.drive, sizeof(out));
    s_vpi_vecval bits[std::size(out)]{};
    for (size_t i = 0; i < std::size(out); ++i)
        bits[i].aval = out[i];
    value.value.vector = bits;
    vpi_put_value(result, &value, nullptr, vpiNoDelay);
    return 0;
}

static void install() {
    s_vpi_systf_data task{};
    task.type = vpiSysTask;
    task.tfname = "$tidefs_eval";
    task.calltf = evaluate;
    vpi_register_systf(&task);
}

extern "C" {
void (*vlog_startup_routines[])() = {install, nullptr};
}
