// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Directed port check for identities impractical to reach by allocating file
// operations. Drive only the public slot pins; never force its watermark.
module watermark_test;
  reg clk=0, command_valid=0, arm=0, completion_ready=0;
  reg [1725:0] sideband=0;
  reg [1023:0] registered=0;
  wire [1725:0] sample;
  wire [454:0] offer;
  wire [512:0] completion_offer;
  wire [192:0] read_offer;
  reg close_req=0, release_req=0;
  wire accepted, rejected, armed_now, closed_now, released_now;
  reg [63:0] session=64'h8000000000000001;
  tidefs_join_slot dut(.proposed(registered),.control_session(session),.registration_valid(1'b1),
    .stored_match(1'b1),.dataset(128'd0),.payload_len(32'd0),.read_ready(1'b0),
    .response_valid(1'b0),.response_tag(128'd0),.response_address(64'd0),
    .response_bytes(6'd0),.response_data(256'd0),.*);
  task tick; begin #1; clk=1; #1; clk=0; #1; end endtask
  task submit(input [63:0] op,input fresh); begin
    command_valid=1; registered[191:128]=op; #1;
    if ({accepted,rejected} !== {fresh,!fresh}) $fatal(1,"wrong disposition for %h",op);
    tick; command_valid=0;
    if (fresh) begin
      if (read_offer !== {1'b1,op,session,64'h0000010000000000}) $fatal(1,"wrong read owner");
      // Addressed abort is an ordinary retirement; no read was issued.
      sideband[1082:955]={op,session}; sideband[1725]=1; tick; sideband=0;
      if (completion_offer !== {1'b1,256'd0,32'd0,32'd5,64'd1,op,session}) $fatal(1,"wrong abort");
      completion_ready=1; tick; completion_ready=0;
    end
    if ({offer[390:387],completion_offer[512],read_offer[192]} !== 6'b010000)
      $fatal(1,"not idle or extra offer for %h",op);
  end endtask
  initial begin
    registered[63:0]=64'h0000000000020001; registered[127:64]=session;
    registered[255:192]=64'h0000010000000000; registered[287:256]=4096;
    registered[319:288]=32'h00010001; registered[895:832]=1; registered[959:896]=1;
    sideband[259]=1; tick; arm=1; #1; if (armed_now!==0) $fatal(1,"reset lost to arm");
    tick; sideband=0; command_valid=1; #1; if (armed_now!==0) $fatal(1,"arm raced command");
    tick; command_valid=0; #1; if (armed_now!==1) $fatal(1,"separate arm required");
    tick; arm=0;
    // A close racing an otherwise admissible command must consume neither
    // the frame nor its reserved error credit. Leave it asserted for a retry.
    registered[191:128]=1; command_valid=1; close_req=1; #1;
    if ({closed_now,accepted,rejected}!==3'b101) $fatal(1,"close lost to fresh command");
    tick; close_req=0; #1;
    if ({accepted,rejected,read_offer[192],completion_offer[512]}!==4'b0100)
      $fatal(1,"closed slot started or completed new work");
    command_valid=0; release_req=1; #1; if (released_now!==1) $fatal(1,"idle drain not released");
    tick; release_req=0; arm=1; #1; if (armed_now!==0) $fatal(1,"reused just-released ID");
    session=session+1'b1; registered[127:64]=session; #1;
    if (armed_now!==1) $fatal(1,"fresh session did not arm after release");
    tick; arm=0;
    submit(0,0); submit(64'h7fffffffffffffff,1); submit(64'h8000000000000000,1);
    submit(64'h7fffffffffffffff,0); submit(64'hffffffffffffffff,1);
    submit(64'hffffffffffffffff,0); submit(0,0); submit(1,0);
    $display("Unsigned admission order holds across bit 63 and does not wrap at MAX"); $finish;
  end
endmodule
