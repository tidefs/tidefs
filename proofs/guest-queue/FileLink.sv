// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Both clients retain a frame until its last word is accepted. Even a
// stalled first word owns the next frame, regardless of competing offers.
module frame_choice(input clk, cold_reset, ready, hip, ordinary, last,
    output invariant, transition);
    wire locked, priority_turn, select_hip, valid;
    tidefs_frame_choice dut(.*);
    wire choose = locked ? priority_turn : (hip && (!ordinary || priority_turn));
    assign invariant = select_hip==choose && valid==(!cold_reset && (choose ? hip : ordinary));
    reg owner, busy;
    always @(posedge clk) begin
        if(cold_reset) begin owner<=1; busy<=0; end
        else if(valid) begin
            busy<=!(ready && last);
            owner<=ready && last ? !choose : choose;
        end else begin owner<=priority_turn; busy<=locked; end
    end
    assign transition = owner==priority_turn && busy==locked;
endmodule

// A lane can upload one request and fetch only its matching saved result.
// Once the peer might own state, a reset quarantines the binding. Loss
// during a reply transfer cannot be reported as a successful download.
module exchange_step(input clk, cold_reset, cancel, priority_lane, present, ready,
    result_valid, success, input [31:0] response, input [17:0] capacity,
    output invariant, transition);
    wire [1:0] phase;
    wire [63:0] operation;
    wire idle, upload, download, announce, consume, fenced;
    tidefs_file_exchange dut(.*);
    localparam IDLE=0, UPLOAD=1, FETCH=2, DOWNLOAD=3;
    wire run = !cancel && !cold_reset && !fenced;
    wire size_ok = priority_lane ? response==0 :
                   response>=16 && response<=capacity && response<=135168;
    wire space = operation!=64'hffffffffffffffff;
    assign invariant = idle==(phase==IDLE) && (!fenced || idle) &&
        (idle || operation!=0) && upload==(run && idle && present && space) &&
        download==(run && phase==FETCH) &&
        consume==(run && (phase==UPLOAD || phase==DOWNLOAD)) &&
        announce==(run && phase==UPLOAD && result_valid && success && size_ok);
    reg [63:0] next_id;
    reg [1:0] next;
    reg retired;
    always @(posedge clk) begin
        retired<=fenced; next<=phase; next_id<=operation;
        if(cold_reset) begin retired<=0; next<=IDLE; next_id<=0; end
        else if(cancel) begin retired<=fenced || operation!=0; next<=IDLE; end
        else if(!fenced) case(phase)
            IDLE: if(present) begin
                if(!space) retired<=1;
                else if(ready) begin next<=UPLOAD; next_id<=operation+1; end
            end
            UPLOAD: if(result_valid) begin
                retired<=!success || !size_ok;
                next<=success && size_ok && !priority_lane ? FETCH : IDLE;
            end
            FETCH: if(ready) next<=DOWNLOAD;
            DOWNLOAD: if(result_valid) begin retired<=!success; next<=IDLE; end
        endcase
    end
    assign transition = phase==next && operation==next_id && fenced==retired;
endmodule
