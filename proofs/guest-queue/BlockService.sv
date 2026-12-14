// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// ReadOnlyBlock.read_exact, flush_exact, id_exact and StableWrite.write_exact
// with write_refused on read-only grants. Compare widened byte arithmetic.
module block_plan_check(input [31:0] kind, input [63:0] sector, sectors,
    input [17:0] input_len, output_len,
    input flush_negotiated, discard_negotiated, zeroes_negotiated, read_only, single_block, output exact);
    wire [2:0] action;
    tidefs_block_plan dut(.*);
    wire [73:0] at = {1'b0,sector,9'b0};
    wire [73:0] capacity = {1'b0,sectors,9'b0};
    wire read_ok = input_len==0 && output_len>0 && output_len<=131072 &&
        output_len%512==0 && at+output_len<=capacity &&
        (!single_block || (output_len==4096 && at%4096==0));
    wire write_ok = !read_only && output_len==0 && input_len>0 && input_len<=131072 &&
        input_len%512==0 && at+input_len<=capacity &&
        (!single_block || (input_len==4096 && at%4096==0));
    wire [2:0] plan = kind==0 ? (read_ok ? 0 : 4) :
                      kind==1 ? (write_ok ? 1 : 4) :
                      kind==4 ? (!flush_negotiated ? 5 :
                                (sector==0 && input_len==0 && output_len==0 ? 2 : 4)) :
                      kind==8 ? (sector==0 && input_len==0 && output_len==20 ? 3 : 4) :
                      !single_block && ((kind==11 && discard_negotiated) || (kind==13 && zeroes_negotiated)) ?
                          (!read_only && sector==0 && input_len==16 && output_len==0 ?
                           (kind==11 ? 6 : 7) : 4) : 5;
    assign exact = action==plan;
endmodule

// Reserve a number when accepting a header that needs storage. Retain the
// counter across function reset and never wrap. Only a matching result
// can make a remote reply visible. A rejected request drains its input.
module block_step(input clk, cold_reset, cancel, storage_idle, input [2:0] action,
    input request_valid, request_last, command_ready, sink_ready,
    input result_valid, input [63:0] result_id, input result_ok, result_stable,
    input [17:0] result_bytes, input [17:0] input_len, output_len,
    input range_valid, range_aligned, input [31:0] range_flags, input [17:0] range_length,
    input reply_ready, output_ready, source_valid, input [4:0] output_size,
    output invariant, transition);
    wire request_ready, command_valid, sink_valid, result_ready, reply_valid, range_taken;
    wire output_valid, source_ready, idle;
    wire [63:0] command_id;
    wire [2:0] phase, op;
    wire [17:0] length, remaining;
    wire [1:0] status;
    tidefs_block_control dut(.*);
    localparam HEADER=0, ISSUE=1, WRITE=2, WAIT_RESULT=3, DROP=4, REPLY=5, DATA=6, RANGE=7;
    wire live = !cold_reset && !cancel;
    wire local_id = op==3;
    wire remote = op<3 || op>=6;
    wire discard = op==6;
    wire flags_ok = discard ? range_flags==0 : range_flags<=1;
    wire success = result_ok && result_bytes==length && (op==0 || result_stable);
    wire accepted = request_ready && request_valid;
    wire matched = result_ready && result_valid && command_id==result_id;
    wire emit = output_ready && output_valid;
    assign invariant = status<=2 && idle==(phase==HEADER && storage_idle) &&
        ((phase!=ISSUE && phase!=WRITE && phase!=WAIT_RESULT) || (remote && command_id!=0)) &&
        (phase!=RANGE || (op>=6 && !(&command_id))) &&
        (phase!=DATA || ((local_id || op==0) && status==0)) &&
        request_ready==(live && ((phase==HEADER && storage_idle) || phase==DROP || phase==RANGE ||
                                (phase==WRITE && sink_ready))) &&
        range_taken==(live && phase==RANGE && request_valid) &&
        command_valid==(live && phase==ISSUE) &&
        sink_valid==(live && phase==WRITE && request_valid) &&
        result_ready==(live && phase==WAIT_RESULT) &&
        reply_valid==(live && phase==REPLY) &&
        output_valid==(live && phase==DATA && (local_id || source_valid)) &&
        source_ready==(live && phase==DATA && !local_id && output_ready);
    reg [2:0] next, operation;
    reg [63:0] id;
    reg [1:0] code;
    reg [17:0] total, left;
    always @(posedge clk) begin
        next<=phase; operation<=op; id<=command_id; code<=status;
        total<=length; left<=remaining;
        if (!live) begin
            next<=HEADER; operation<=4; code<=1; total<=0; left<=0;
            if (cold_reset) id<=0;
        end else case (phase)
            HEADER: if (accepted) begin
                total<=action==1 ? input_len : output_len;
                operation<=action;
                if (action>=6 && !request_last && !(&command_id)) begin
                    next<=RANGE; code<=1;
                end else if (action<3 && !(&command_id)) begin
                    id<=command_id+1; next<=ISSUE; code<=1;
                end else begin
                    next<=request_last ? REPLY : DROP;
                    code<=action==3 ? 0 : action==5 ? 2 : 1;
                end
            end
            ISSUE: if (command_ready) next<=op==1 ? WRITE : WAIT_RESULT;
            WRITE: if (accepted && request_last) next<=WAIT_RESULT;
            WAIT_RESULT: if (matched) begin code<=success ? 0 : 1; next<=REPLY; end
            DROP: if (accepted && request_last) next<=REPLY;
            RANGE: if (range_taken && request_last) begin
                if (flags_ok && range_valid && (!discard || range_aligned)) begin
                    id<=command_id+1; next<=ISSUE; total<=range_length;
                    if (range_flags==1 && range_aligned) operation<=6;
                end else begin
                    code<=flags_ok ? 1 : 2; next<=REPLY;
                end
            end
            REPLY: if (reply_ready) begin
                left<=length;
                next<=status==0 && (local_id || op==0) ? DATA : HEADER;
            end
            DATA: if (emit) begin
                left<=remaining-output_size;
                if (remaining==output_size) next<=HEADER;
            end
        endcase
    end
    assign transition = phase==next && op==operation && command_id==id && status==code &&
        length==total && remaining==left;
endmodule
