// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Stop-and-wait: only a complete validated frame can advance the ordinal.
// A timeout retries the same immutable buffer once. A cancelled packet
// transmitter must drain independently before the attachment becomes idle.
module link_step(input clk, cold_reset, cancel, request, configured, online, file_frame,
    input [2:0] op, input [8:0] count,
    input put, take, packet_idle, sent, accepted, refused, expired, result_ready,
    output invariant, transition);
    wire idle, admit, sink_ready, source_valid, launch, listen, result_valid, success;
    wire fenced, retry, terminal, next_sector, first, abort_packet;
    wire refused_result;
    wire [2:0] phase, kind;
    wire [8:0] ordinal, total;
    wire [4:0] beat;
    tidefs_link_control dut(.*);
    localparam IDLE=0, FILL=1, LAUNCH=2, TX=3, WAITING=4, DATA=5, GOOD=6, BAD=7;
    wire run = !cold_reset && !cancel;
    wire active = phase!=IDLE && phase!=GOOD && phase!=BAD;
    wire live = run && online && !fenced;
    wire final_word = beat==31;
    wire block_edit = kind==1 || kind==6 || kind==7;
    wire may_refuse = !file_frame && terminal && block_edit;
    wire ack = listen && accepted && !expired && (!refused || may_refuse);
    wire advance = live && !terminal && ((phase==WAITING && ack && kind==1) ||
                        (phase==DATA && take && final_word));
    wire single = op==2 || (op>=6 && !file_frame);
    wire valid_op = op==2 ? count==0 : (op<2 || single) && count!=0 && count<=(file_frame ? 264 : 256);
    assign invariant = idle==(phase==IDLE && packet_idle) && admit==(idle && run) &&
        first==(admit && request) && terminal==(ordinal+1==total) &&
        (!(active || phase==GOOD) || ((kind<=2 || kind>=6) && ordinal<total && total<=264 && !fenced &&
            ((kind!=2 && kind<6) || total==1))) && (phase!=BAD || fenced) &&
        (phase!=FILL || kind==1) && (phase!=DATA || kind==0) &&
        (phase!=GOOD || terminal) && (phase==DATA || phase==FILL || beat==0) &&
        sink_ready==(live && phase==FILL) && source_valid==(live && phase==DATA) &&
        launch==(live && phase==LAUNCH && packet_idle) && listen==(live && phase==WAITING) &&
        abort_packet==(cancel || !online || phase==BAD) && next_sector==advance &&
        (!refused_result || (phase==GOOD && block_edit)) &&
        result_valid==(run && (phase==GOOD || phase==BAD)) &&
        success==(run && phase==GOOD && !refused_result);
    reg [2:0] state, operation;
    reg [8:0] index, limit;
    reg [4:0] word_no;
    reg lock_out, repeated, refused_next;
    always @(posedge clk) begin
        state<=phase; operation<=kind; index<=ordinal; limit<=total; word_no<=beat;
        lock_out<=fenced; repeated<=retry;
        refused_next<=refused_result;
        if (cold_reset) begin
            state<=IDLE; lock_out<=0; word_no<=0; repeated<=0; index<=0; limit<=0; operation<=0;
            refused_next<=0;
        end else if (cancel) begin
            state<=IDLE; word_no<=0; lock_out<=fenced || active;
            refused_next<=0;
        end else if (active && !online) begin
            state<=BAD; lock_out<=1; word_no<=0;
        end else if (advance) begin
            state<=kind==1 ? FILL : LAUNCH; word_no<=0; index<=ordinal+1; repeated<=0;
        end else case(phase)
            IDLE: if (first) begin
                operation<=op; index<=0; limit<=single ? 1 : count; repeated<=0;
                if (!configured || !online || fenced || !valid_op) begin state<=BAD; lock_out<=1; end
                else state<=op==1 ? FILL : LAUNCH;
            end
            FILL: if (put) begin word_no<=beat+1; if (final_word) state<=LAUNCH; end
            LAUNCH: if (packet_idle) state<=TX;
            TX: if (sent) state<=WAITING;
            WAITING: if (expired) begin
                if (retry) begin state<=BAD; lock_out<=1; end
                else begin repeated<=1; state<=LAUNCH; end
            end else if (ack) begin
                state<=kind==0 ? DATA : GOOD;
                refused_next<=refused;
            end
            DATA: if (take) begin word_no<=beat+1; if (final_word) state<=GOOD; end
            GOOD, BAD: if (result_ready) begin state<=IDLE; refused_next<=0; end
        endcase
    end
    assign transition = phase==state && kind==operation && ordinal==index && total==limit &&
        beat==word_no && fenced==lock_out && retry==repeated && refused_result==refused_next;
endmodule

// The bridge may drain a frame while this sector lane is not listening.
// It may not treat a later suffix as a new frame or wrap a long frame.
module capture_step(input clk, cold_reset, listen, valid, last, long_frame,
    output invariant, transition);
    wire dropped, store, complete;
    wire [6:0] position;
    tidefs_mac_capture dut(.*);
    wire eligible = !cold_reset && listen && !dropped;
    wire end_at = position==(long_frame ? 83 : 19);
    assign invariant = position<=83 && store==(eligible && valid) &&
        complete==(eligible && valid && last && end_at);
    reg discard;
    reg [6:0] offset;
    always @(posedge clk) begin
        discard<=dropped; offset<=position;
        if(cold_reset || (valid && last)) begin discard<=0; offset<=0; end
        else if(valid) begin
            if(!eligible || position==83) discard<=1;
            else offset<=position+1;
        end else if(!listen && position!=0) discard<=1;
    end
    assign transition = position==offset && dropped==discard;
endmodule
