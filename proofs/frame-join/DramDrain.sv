// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Inductive safety model for the LiteX control circuit. No timing assumptions
// on command acceptance, write demand, read returns or client stalls.
`timescale 1ns/1ps
module dram_drain(input clk, cold_reset, flush, start_valid,
    input sink_valid, sink_last, input [5:0] sink_bytes,
    input cmd_ready, wdata_ready, rdata_valid, hash_ready, hash_done,
    input [2:0] hash_code, input source_ready, result_ready,
    output invariant, transition);
    wire start_ready, sink_ready, cmd_valid, cmd_we, wdata_valid;
    wire put, returned, hash_valid, source_valid, result_valid;
    wire [2:0] phase, result_code;
    wire [7:0] filled, issued, served, visible, cursor;
    wire cancelled, short_frame;
    tidefs_dram_control dut(.*);

    localparam IDLE=0, STORE=1, LOAD=2, SEND=3, REPORT=4;
    wire dropping = flush || cancelled;
    wire full = filled == 128 && served == 128;
    wire busy = phase == STORE || phase == LOAD;
    wire stalled = cmd_valid && !cmd_ready;
    wire command = cmd_valid && cmd_ready;
    wire data = (wdata_valid && wdata_ready) || returned;
    wire consumed = (hash_valid && hash_ready) || (source_valid && source_ready);
    wire debt = issued != served;
    wire good = !short_frame && result_code == 0;
    wire quiet = !(start_ready || sink_ready || hash_valid || source_valid || result_valid);

    // State invariant: an ordered untagged stream never borrows capacity
    // from a later owner. Only a fully returned, checked page can escape.
    assign invariant = phase <= REPORT && filled <= 128 && issued <= filled &&
        served <= issued && visible <= served && cursor <= 128 &&
        (phase != IDLE || (filled == 0 && !cancelled && !short_frame && cursor == 0)) &&
        (phase != STORE || (cursor == 0 && visible == 0)) &&
        (phase != LOAD || (filled == 128 && !short_frame && cursor <= visible)) &&
        (phase != SEND || (full && good && cursor < 128)) &&
        (phase != REPORT || (issued == served && (!good || (full && cursor == 128)))) &&
        (!cancelled || busy) &&
        (!dropping || quiet) && (!cold_reset || (quiet && !cmd_valid && !wdata_valid)) &&
        (!cmd_valid || (busy && issued < filled && cmd_we == (phase == STORE))) &&
        (wdata_valid == (!cold_reset && phase == STORE && debt)) &&
        (returned == (!cold_reset && phase == LOAD && debt && rdata_valid)) &&
        (!put || (sink_valid && sink_ready && sink_bytes == 32 &&
            sink_last == (filled == 127) && phase == STORE && filled < 128)) &&
        (!hash_valid || (phase == LOAD && cursor < visible)) &&
        (!source_valid || phase == SEND) && (!start_ready || phase == IDLE) &&
        (!result_valid || phase == REPORT);

    // Independent event counts. A change of phase cannot retire a stalled
    // offer, a command without its data or a pending cancelled transaction.
    reg reset_edge, must_hold, same_phase, was_write, must_drain, stop;
    reg [7:0] next_issued, next_served, next_filled, next_cursor;
    reg [2:0] previous;
    reg authorized, last_word, complete, accepted;
    always @(posedge clk) begin
        reset_edge <= cold_reset;
        previous <= phase;
        was_write <= cmd_we;
        must_hold <= stalled;
        same_phase <= busy && (stalled || debt || command);
        must_drain <= busy && dropping;
        stop <= dropping;
        next_issued <= issued + command;
        next_served <= served + data;
        next_filled <= filled + put;
        next_cursor <= cursor + consumed;
        complete <= full && !short_frame;
        accepted <= start_valid && start_ready;
        authorized <= phase == LOAD && cursor == 128 && full && hash_done && hash_code == 0;
        last_word <= source_valid && source_ready && cursor == 127;
    end
    assign transition = reset_edge ? phase == IDLE : (
        (!same_phase || phase == previous) &&
        (!must_hold || cold_reset || (cmd_valid && cmd_we == was_write)) &&
        (!(busy && previous == phase) ||
            (issued == next_issued && served == next_served && filled == next_filled)) &&
        (phase != STORE || previous == STORE || accepted) &&
        (phase != LOAD || (previous == LOAD ? cursor == next_cursor :
            (previous == STORE && complete && issued == 0 && served == 0 && cursor == 0))) &&
        (!must_drain || (phase == IDLE || (phase == previous && cancelled))) &&
        (!stop || (phase == IDLE || cancelled)) &&
        (phase != SEND || (previous == SEND ? cursor == next_cursor : (authorized && cursor == 0))) &&
        (phase != REPORT || !good || previous == REPORT || last_word));
endmodule
