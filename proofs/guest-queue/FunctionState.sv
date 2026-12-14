// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Reject skipped negotiation, freeze a faulted attachment and wait for every
// queue before reporting reset. The two functions instantiate separate owners.
module function_step(input clk, cold_reset, flr, status_write, input [7:0] value,
    input supported, configured, drained, fault, read_isr, completion,
    output invariant, transition);
    wire [7:0] status;
    wire [1:0] isr;
    wire run, draining, clear;
    tidefs_function_state dut(.*);
    wire reset = flr || (status_write && value==0);
    wire fail = status_write && value[7];
    wire valid = status==0 || status==1 || status==3 || status==11 || status==15;
    wire active = !(reset || draining || cold_reset);
    assign invariant = (valid || status[7] || status[6]) &&
        run==(active && status==15 && !fault && !fail) &&
        clear==(cold_reset || ((reset || draining) && drained));
    reg [7:0] expected;
    reg [1:0] interrupts;
    reg wait_for_drain;
    always @(posedge clk) begin
        expected <= status;
        interrupts <= read_isr ? 0 : isr;
        wait_for_drain <= 0;
        if (cold_reset || reset || draining) begin
            interrupts <= 0;
            if (cold_reset || drained) expected<=0;
            else wait_for_drain <= 1;
        end else if (status==15 && fault) begin
            interrupts[1]<=1;
            expected<=79;
        end else if (fail) expected<=status | 128;
        else begin
            if (completion && status==15) interrupts[0]<=1;
            if (status_write) case (status)
                0: if (value==1) expected<=1;
                1: if (value==3) expected<=3;
                3: if (value==11 && supported) expected<=11;
                11: if (value==15 && configured) expected<=15;
            endcase
        end
    end
    assign transition = expected==status && draining==wait_for_drain && isr==interrupts;
endmodule

// Subtract framing from the cumulative stream before counting data.
// A span may include the end of the header or the final status byte.
module segment_check(input [6:0] count, input [5:0] segments, input [31:0] size,
    input writable, more, single_block, input [17:0] input_bytes, capacity, output exact);
    wire allowed, payload;
    tidefs_block_span dut(.*);
    wire [32:0] incoming = {15'b0,input_bytes} + (writable ? 0 : {1'b0,size});
    wire [32:0] outgoing = {15'b0,capacity} + (writable ? {1'b0,size} : 0);
    wire [32:0] out_data = outgoing - (!more && writable);
    wire [32:0] start = input_bytes<16 ? 16 : input_bytes;
    wire [32:0] data = writable ? out_data-capacity : incoming>start ? incoming-start : 0;
    wire shape = writable ? incoming>=16 && (incoming==16 || out_data==0) :
                            more && capacity==0;
    wire [32:0] budget = single_block ? 4096 : 131072;
    wire valid = count<64 && size!=0 && shape && incoming<=budget+16 && out_data<=budget &&
                 segments+(data!=0)<=(single_block ? 1 : 32) && data<=4096;
    assign exact = allowed==valid && (!allowed || payload==(data!=0));
endmodule

// A retired read contributes a prefix of exactly one guest span. No byte
// above the DMA size may contribute to a service beat or saved prefix.
module beat_check(input [4:0] filled, input [17:0] available,
    input [127:0] saved, incoming, output exact);
    wire [4:0] take, report;
    wire partial;
    wire [127:0] merged;
    tidefs_queue_beat dut(.*);
    wire [4:0] prior = filled==16 ? 0 : filled;
    wire [18:0] offered = {1'b0,available}+prior;
    wire [4:0] kept = offered<16 ? offered[4:0] : 16;
    wire [15:0] bytes_ok;
    for (genvar i=0; i<16; i=i+1) begin
        wire [7:0] needed = i<prior ? saved[8*i+:8] : incoming[8*(i-prior)+:8];
        assign bytes_ok[i] = i>=kept || merged[8*i+:8]==needed;
    end
    assign exact = filled>16 || available==0 ||
        (prior+take==kept && take>0 && take<=available &&
         partial==(filled<16 && offered<16) && (partial || report==kept) && &bytes_ok);
endmodule

module interrupt_step(input clk, clear, published, polled, suppress,
    output invariant, transition);
    wire due, interrupt;
    tidefs_queue_interrupt dut(.*);
    assign invariant = interrupt==(due && polled && !suppress && !clear);
    reg expected;
    always @(posedge clk) begin
        expected <= due;
        if (clear || polled) expected<=0;
        else if (published) expected<=1;
    end
    assign transition = due==expected;
endmodule

// One saved FUSE span. Check the totals with independent full-width sums.
// A prefix may end in the middle of either header. The last span may not.
module file_span_check(input [31:0] size, input [17:0] input_bytes, capacity, reply_length,
    input hiprio, writable, more, input [6:0] count, output exact);
    wire allowed, fits;
    tidefs_file_span dut(.*);
    wire [32:0] incoming = {15'b0,input_bytes} + (writable ? 0 : {1'b0,size});
    wire [32:0] outgoing = {15'b0,capacity} + (writable ? {1'b0,size} : 0);
    wire direction = writable ? (!hiprio && incoming>=40) : capacity==0;
    wire complete = incoming>=40 && (hiprio ? outgoing==0 : outgoing>=16);
    wire valid = count<64 && size!=0 && direction && incoming<=135168 &&
                 outgoing<=135168 && (more || complete);
    wire sized = hiprio ? reply_length==0 : reply_length>=16 && reply_length<=capacity;
    assign exact = allowed==valid && fits==sized;
endmodule
