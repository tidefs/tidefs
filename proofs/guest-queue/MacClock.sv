// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// One slot. The two clocks can tick independently or together. Either
// first stage may take extra ticks to see a change, but cannot invent one.
module slot_step(input clk, cold_reset, produce, consume, writer, reader,
                 input see_post, see_return, output invariant, transition);
    reg post, p1, p2, done, d1, d2;
    wire publish = writer && produce && post == d2;
    wire retire = reader && consume && p2 != done;
    // There is at most one change travelling around the round trip.
    wire [4:0] edges = {post,p1,p2,done,d1} ^ {p1,p2,done,d1,d2};
    assign invariant = (edges & (edges-1'b1)) == 0;
    assign transition = (!publish || post==done) && (!retire || post!=done);
    always @(posedge clk) begin
        if (cold_reset) begin post<=0; p1<=0; p2<=0; done<=0; d1<=0; d2<=0; end
        else begin
            if (publish) post<=!post;
            if (reader) begin if (see_post) p1<=post; p2<=p1; end
            if (retire) done<=!done;
            if (writer) begin if (see_return) d1<=done; d2<=d1; end
        end
    end
endmodule

// The trusted sender holds the last beat while the sealed frame is away.
module tx_seal_step(input clk, cold_reset, valid, last, returned, output invariant, transition);
    wire ready, store, posted, waiting;
    wire [6:0] index;
    tidefs_tx_seal dut(.*);
    wire end_ok = index==19 || index==83;
    wire take = valid && !cold_reset && !waiting && (last ? end_ok : index<83);
    assign invariant = index<=83 && (!waiting || end_ok) && store==take &&
        ready==(!cold_reset && (waiting ? last && returned==posted : !last && index<83));
    reg pending, token;
    reg [6:0] cursor;
    always @(posedge clk) begin
        pending<=waiting; token<=posted; cursor<=index;
        if (cold_reset) begin pending<=0; token<=0; cursor<=0; end
        else if (waiting && valid && ready) begin pending<=0; cursor<=0; end
        else if (take && last) begin pending<=1; token<=!posted; end
        else if (take) cursor<=index+1;
    end
    assign transition = pending==waiting && token==posted && cursor==index;
endmodule

// Keep a refusal sticky through the last beat even if space appears.
module rx_seal_step(input clk, cold_reset, valid, last, good, full_word, input [1:0] returned,
                    output invariant, transition);
    wire slot, store, drop, rejected;
    wire [1:0] posted;
    wire [6:0] index;
    tidefs_rx_seal dut(.*);
    wire space = posted[slot]==returned[slot];
    wire usable = !rejected && full_word && space;
    wire publish = valid && last && usable && good && (index==19 || index==83);
    assign invariant = index<=83 && store==(!cold_reset && valid && usable) &&
        drop==(!cold_reset && valid && last && !publish);
    reg bank, refuse;
    reg [1:0] tokens;
    reg [6:0] cursor;
    always @(posedge clk) begin
        bank<=slot; refuse<=rejected; tokens<=posted; cursor<=index;
        if (cold_reset) begin bank<=0; refuse<=0; tokens<=0; cursor<=0; end
        else if (valid && last) begin
            refuse<=0; cursor<=0;
            if (publish) begin bank<=!slot; tokens[slot]<=!posted[slot]; end
        end else if (valid) begin
            if (!usable || index==83) refuse<=1;
            else cursor<=index+1;
        end
    end
    assign transition = bank==slot && refuse==rejected && tokens==posted && cursor==index;
endmodule

// One-cycle memory. The RAM output holds whenever fetch is low. Only a
// terminal transfer can return a token. The writer owns frame lengths.
module drain_step(input clk, cold_reset, ready, last, pair, input [1:0] posted,
                  output invariant, transition);
    wire valid, fetch, slot;
    wire [1:0] returned;
    wire [6:0] address;
    tidefs_frame_drain dut(.*);
    wire pending = returned[slot]!=posted[slot];
    assign invariant = fetch==(!cold_reset && (valid ? ready && !last : pending)) &&
        (valid || address==0);
    reg bank, running;
    reg [1:0] tokens;
    reg [6:0] cursor;
    always @(posedge clk) begin
        bank<=slot; running<=valid; tokens<=returned; cursor<=address;
        if (cold_reset) begin bank<=0; running<=0; tokens<=0; cursor<=0; end
        else if (valid && ready && last) begin
            bank<=slot^pair; running<=0; tokens[slot]<=!returned[slot]; cursor<=0;
        end else if (fetch) begin running<=1; cursor<=address+1; end
    end
    assign transition = bank==slot && running==valid && tokens==returned && cursor==address;
endmodule
