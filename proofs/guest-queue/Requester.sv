// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Compare both aligned windows with the queue's authorized byte interval.
module window_check(input [63:0] address, input [4:0] size,
    input [127:0] data, prefix, suffix, output invariant);
    wire [63:0] aligned, following;
    wire [15:0] head_be, tail_be;
    wire [127:0] head_data, tail_data, joined;
    wire split;
    tidefs_dma_window dut(.*);
    wire [255:0] packed_out = {tail_data,head_data}, incoming = {suffix,prefix};
    wire [31:0] lanes = {tail_be,head_be};
    wire [5:0] start = address[3:0], finish = start+size;
    wire [31:0] placement;
    wire [15:0] capture;
    for (genvar n=0; n<32; n=n+1) begin
        wire enabled = start<=n && n<finish;
        wire [3:0] pos = n-start;
        assign placement[n] = lanes[n]==enabled &&
            packed_out[8*n+:8]==(enabled ? data[8*pos+:8] : 0);
    end
    for (genvar n=0; n<16; n=n+1) begin
        assign capture[n] = joined[8*n+:8]==(n<size ? incoming[8*(start+n)+:8] : 0);
    end
    wire allowed = size!=0 && size<=16 && {1'b0,address}+size<=65'h0ffffffffffffffff;
    assign invariant = !allowed || (aligned[3:0]==0 && aligned+start==address &&
        split==(finish>16) && (!split || {1'b0,following}=={1'b0,aligned}+16) &&
        &placement && &capture);
endmodule

// A stalled choice is the next first priority. The queue retains its offer.
// A different tag may complete on the same edge as a new request.
module arbiter_step(input clk, cold_reset, input [2:0] request, waiting,
    input dma_ready, cpl_valid, cpl_function, input [1:0] cpl_tag,
    output invariant, transition);
    wire [1:0] cursor, dma_tag;
    wire [2:0] issue, complete;
    wire dma_function, dma_valid, quarantine, unexpected;
    tidefs_dma_arbiter dut(.*);
    wire [1:0] next = cursor==2 ? 0 : cursor+1;
    wire [1:0] last = cursor==0 ? 2 : cursor-1;
    wire [1:0] pick = request[cursor] ? cursor : request[next] ? next : last;
    wire [2:0] match = waiting & {cpl_function && cpl_tag==2,
        cpl_function && cpl_tag==1, !cpl_function && cpl_tag==0};
    wire response = !cold_reset && cpl_valid;
    assign invariant = cursor<3 && dma_valid==(!cold_reset && |request) &&
        (!dma_valid || (dma_tag==pick && dma_function==(pick!=0))) &&
        issue==((dma_valid && dma_ready) ? (3'b001<<pick) : 0) &&
        unexpected==(response && !match) &&
        complete==((response && !quarantine) ? match : 0);
    reg [1:0] priority_next;
    reg isolated;
    always @(posedge clk) begin
        priority_next<=cursor;
        if (cold_reset) priority_next<=0;
        else if (dma_valid) priority_next<=!dma_ready ? pick : (pick==2 ? 0 : pick+1);
        isolated<=!cold_reset && (quarantine || unexpected);
    end
    assign transition = cursor==priority_next && quarantine==isolated;
endmodule

// Phases: start, issue tail, issue flush, await prefix, await final, trapped.
// No cancellation input: local reset cannot cancel an accepted transfer.
module lane_step(input clk, cold_reset, valid, write, split, issue, complete, failed,
    output invariant, transition);
    wire [2:0] phase;
    wire request, tail, flush, waiting, accepted, retire, save, trapped;
    tidefs_dma_control dut(.*);
    wire initial_offer = phase==0 && valid;
    wire active = !cold_reset;
    wire returned = active && complete && waiting;
    assign invariant = phase<=5 && tail==(phase==1) && flush==(phase==2) &&
        waiting==(phase==3 || phase==4) && trapped==(phase==5) &&
        request==(active && (initial_offer || tail || flush)) &&
        accepted==(active && initial_offer && issue) &&
        save==(returned && phase==3 && !failed) &&
        retire==(returned && ((phase==3 && failed) || (phase==4 && !(failed && write))));
    reg [2:0] expected;
    always @(posedge clk) begin
        expected<=phase;
        if (cold_reset) expected<=0;
        else if (request && issue) begin
            if (flush) expected<=4;
            else if (write) expected<=initial_offer && split ? 1 : 2;
            else expected<=initial_offer && split ? 3 : 4;
        end else if (returned) begin
            if (phase==3) expected<=failed ? 0 : 1;
            else expected<=failed && write ? 5 : 0;
        end
    end
    assign transition = phase==expected;
endmodule
