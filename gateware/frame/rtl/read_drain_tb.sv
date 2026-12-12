// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Exercise the two issued-read credits through the reader's public handshake.
// Every operation reuses the same address. No timeout stands in for a return.
module read_drain_test;
  reg clk=0, accepted=0, beat_ready=1, held=0, read_ready=0, response_valid=0;
  reg [1023:0] proposed=0;
  reg [1725:0] sideband=0;
  localparam [63:0] address=64'h0000010000000000;
  reg [63:0] response_address=address;
  reg [127:0] response_tag=0;
  wire [192:0] read_offer;
  wire [1725:0] stream;
  wire reads_drained;
  tidefs_stage_reader dut(.response_bytes(6'd32),.response_data({32{8'hce}}),.*);
  task tick; begin #1; clk=1; #1; clk=0; #1; end endtask
  task start(input [63:0] op); begin
    proposed[191:64]={op,64'd1}; accepted=1; tick; accepted=0;
  end endtask
  task issue; begin
    if (read_offer!=={1'b1,proposed[191:64],address}) $fatal(1,"missing registered read");
    read_ready=1; tick; read_ready=0;
    if (read_offer!==0 || reads_drained!==0) $fatal(1,"request not recorded");
  end endtask
  task abort_current; begin
    sideband[1082:955]=proposed[191:64]; sideband[1725]=1; #1;
    if (stream[257]!==0) $fatal(1,"abort forwarded a beat");
    tick; sideband=0;
  end endtask
  initial begin
    proposed[255:192]=address; sideband[259]=1; tick; sideband=0;
    start(1); abort_current; // an offered but unissued read owes nothing
    if (reads_drained!==1) $fatal(1,"unissued read prevented drain");
    start(2); issue; abort_current;
    start(3); issue; abort_current;
    start(4); read_ready=1; #1;
    if (read_offer!==0 || reads_drained!==0) $fatal(1,"third read offered while full");
    tick; read_ready=0;
    // Return the younger of two cancelled transactions. A duplicate cannot
    // free the older credit. Neither response supplies bytes to operation 4.
    response_valid=1; response_tag={64'd3,64'd1}; #1;
    if (stream[257]!==0) $fatal(1,"retired read forwarded");
    tick; tick;
    if (reads_drained!==0) $fatal(1,"duplicate drained an unrelated read");
    // Issue 4 on the edge that returns 2. They occupy different entries.
    response_tag={64'd2,64'd1}; issue;
    response_tag={64'd4,64'd1}; abort_current; response_valid=0;
    if (reads_drained!==1) $fatal(1,"abort and exact response left phantom credit");
    // Below the dispatch watermark: even if a caller reuses the same token
    // twice, one response is not evidence that both reads have returned.
    start(5); issue; abort_current; start(5); issue; abort_current;
    response_valid=1; response_tag={64'd5,64'd1}; tick;
    if (reads_drained!==0) $fatal(1,"one response discharged two equal tokens");
    tick; response_valid=0;
    if (reads_drained!==1) $fatal(1,"second response did not drain remaining token");
    $display("Issued reads drain across saturation, reverse returns and abort/response races"); $finish;
  end
endmodule
