// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// A checked packet has exactly one consumer. A request may leave only
// after readback and header checks. An ordinary reply needs a second pass.
module file_step(input clk, cancel, priority_lane, present, free_bank, offline, end_input,
    padded, checked_ok, damaged, first_valid, header_ok, sent, result, result_ok,
    admit_reply, delivered, output invariant, transition);
    wire [3:0] phase;
    wire idle, start, fill, pad, inspect, transmit, receive, publish, deliver, release_bank, failed;
    wire returning, error_reply, error_data, discard;
    tidefs_file_control dut(.*);
    localparam IDLE=0, REQUEST=1, REQUEST_PAD=2, REQUEST_TEST=3, SEND=4,
               WAIT_RESULT=5, RESPONSE=6, RESPONSE_PAD=7, RESPONSE_TEST=8,
               REPORT=9, DATA=10, REFUSE=11, FORGOT=12, ERROR_REPLY=13, ERROR_DATA=14;
    wire live = !cancel;
    wire valid = checked_ok && !damaged;
    wire network_phase = phase>=SEND && phase<=REPORT;
    wire unavailable = offline && network_phase;
    wire accepted = !offline && result && free_bank && phase==WAIT_RESULT;
    wire request = phase==IDLE && present && free_bank;
    wire reply = accepted && result_ok && !priority_lane;
    wire readback = phase==RESPONSE_TEST || phase==REQUEST_TEST;
    wire readable = valid && (phase==SEND || phase==DATA);
    assign invariant = phase<=ERROR_DATA && idle==(phase==IDLE) &&
        start==(live && (request || reply)) &&
        returning==(phase>=RESPONSE && phase<=DATA) &&
        fill==(live && (phase==REQUEST || (phase==RESPONSE && !offline))) &&
        pad==(live && (phase==REQUEST_PAD || (phase==RESPONSE_PAD && !offline))) &&
        inspect==(live && !unavailable && readback && valid && first_valid) &&
        transmit==(live && !offline && phase==SEND && valid) &&
        receive==(live && !offline && phase==WAIT_RESULT && free_bank) &&
        publish==(live && ((phase==REPORT && valid && !offline) ||
                           phase==FORGOT || phase==REFUSE || phase==ERROR_REPLY)) &&
        failed==(phase==REFUSE) && deliver==(live && phase==DATA && valid) &&
        error_reply==(phase==ERROR_REPLY) && error_data==(live && phase==ERROR_DATA) &&
        discard==(phase==ERROR_REPLY || phase==ERROR_DATA || (offline && phase==FORGOT)) &&
        (!offline || !transmit) &&
        release_bank==(live && readable && (phase==SEND ? !offline && sent : delivered));
    reg [3:0] next;
    always @(posedge clk) begin
        next<=phase;
        if(cancel) next<=IDLE;
        else if(unavailable) next<=priority_lane ? FORGOT : ERROR_REPLY;
        else case(phase)
            IDLE: if(request) next<=REQUEST;
            REQUEST: if(end_input) next<=REQUEST_PAD;
            RESPONSE: if(end_input) next<=RESPONSE_PAD;
            REQUEST_PAD: if(padded) next<=REQUEST_TEST;
            RESPONSE_PAD: if(padded) next<=RESPONSE_TEST;
            REQUEST_TEST, RESPONSE_TEST:
                if(damaged || (checked_ok && first_valid && !header_ok)) next<=REFUSE;
                else if(checked_ok && first_valid)
                    next<=phase==RESPONSE_TEST ? REPORT : !offline ? SEND :
                          priority_lane ? FORGOT : ERROR_REPLY;
            SEND: if(valid && sent) next<=WAIT_RESULT;
            WAIT_RESULT: if(accepted) next<=!result_ok ? REFUSE : priority_lane ? FORGOT : RESPONSE;
            REPORT: if(admit_reply && valid) next<=DATA;
            DATA: if(delivered && valid) next<=IDLE;
            FORGOT: if(admit_reply) next<=IDLE;
            ERROR_REPLY: if(admit_reply) next<=ERROR_DATA;
            ERROR_DATA: if(delivered) next<=IDLE;
        endcase
    end
    assign transition = phase==next;
endmodule

// Full 32-bit wire lengths, not merely their low 18 bits. Only negative
// Linux errno replies have a nonzero error, and they carry no body.
module file_header_check(input [127:0] first, input [17:0] length, capacity, reply_length,
    input [63:0] request_id, input priority_lane, input [7:0] status, output exact);
    wire request_ok, reply_ok, result_ok;
    tidefs_file_header dut(.*);
    wire [31:0] code = first[63:32];
    wire is_forget = code==2 || code==42;
    wire request = first[31:0]==length && length>=40 && length<=135168 &&
        (priority_lane ? is_forget && (code==2 ? length==48 : length>=48 && length%16==0) :
          !is_forget && code!=36 && first[127:64]!=0);
    wire response = first[31:0]==reply_length && first[127:64]==request_id &&
        (code==0 || ($signed(code)<0 && $signed(code)>-512 && reply_length==16));
    wire valid = status==0 && (priority_lane ? reply_length==0 :
        reply_length>=16 && reply_length<=capacity && reply_length<=135168);
    assign exact = request_ok==request && reply_ok==response && result_ok==valid;
endmodule

// A split output header must carry the same unique and no body. Check
// every legal countdown, including a split inside the errno or unique.
module file_error_check(input [63:0] request_id, input [4:0] remaining, output exact);
    wire [127:0] data;
    tidefs_file_error dut(.*);
    wire [127:0] expected = {request_id, -32'sd5, 32'd16};
    wire [16:0] match;
    for (genvar n=0; n<=16; n=n+1) begin: chunk
        assign match[n] = remaining!=n || data==(expected >> (8*(16-n)));
    end
    assign exact = (&match) && (remaining<=16 || data==0);
endmodule
