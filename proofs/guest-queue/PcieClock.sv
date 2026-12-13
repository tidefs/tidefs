// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// The toggle circuit is checked separately by slot_step in MacClock.sv.
// These checks compare each side to its local protocol on every edge,
// including arbitrary delays before the remote toggle becomes visible.
module call_step(input clk, cold_reset, valid, returned, reply_ready,
    output invariant, transition);
    wire posted, ready, capture, reply_valid, waiting;
    tidefs_pcie_call dut(.*);
    wire arrived = waiting && posted==returned && !cold_reset;
    assign invariant = !(waiting && reply_valid) && ready==(!cold_reset && !waiting && !reply_valid) &&
        capture==arrived;
    reg next_post, next_wait, next_reply;
    always @(posedge clk) begin
        next_post<=!cold_reset && (posted ^ (valid && ready));
        next_wait<=!cold_reset && ((valid && ready) || (waiting && !arrived));
        next_reply<=!cold_reset && (arrived || (reply_valid && !reply_ready));
    end
    assign transition = posted==next_post && waiting==next_wait && reply_valid==next_reply;
endmodule

module serve_step(input clk, cold_reset, posted, ready, complete, output invariant, transition);
    wire returned, capture, valid, active, finish;
    tidefs_pcie_serve dut(.*);
    wire accept = valid && ready;
    wire retire = !cold_reset && (active || accept) && complete;
    assign invariant = !(valid && active) && finish==retire &&
        capture==(!cold_reset && !valid && !active && posted!=returned);
    reg next_done, next_valid, next_active;
    always @(posedge clk) begin
        next_done<=!cold_reset && (returned ^ retire);
        next_valid<=!cold_reset && (capture || (valid && !accept));
        next_active<=!cold_reset && !retire && (active || accept);
    end
    assign transition = returned==next_done && valid==next_valid && active==next_active;
endmodule

// A level held through completion cannot request two resets. A pulse
// during an earlier BAR transaction still owes exactly one reset.
module flr_step(input clk, cold_reset, flr, earlier, returned, quarantine, irq_pending,
    output invariant, transition);
    wire posted, blocked, done, irq;
    wire [1:0] phase;
    tidefs_pcie_flr dut(.*);
    wire pending = phase==1 || (phase==0 && flr);
    wire launch = pending && !earlier;
    wire finish = phase==2 && posted==returned && !quarantine && !cold_reset && !irq_pending;
    assign invariant = blocked==(phase!=0 || flr) && done==finish &&
        irq==(irq_pending && !cold_reset && phase==0 && !flr);
    reg [1:0] expected;
    reg next_post;
    always @(posedge clk) begin
        next_post<=!cold_reset && (posted ^ launch);
        expected<=phase;
        if (cold_reset) expected<=0;
        else if (pending) expected<=earlier ? 1 : 2;
        else if (finish) expected<=flr ? 3 : 0;
        else if (phase==3 && !flr) expected<=0;
    end
    assign transition = posted==next_post && phase==expected;
endmodule
