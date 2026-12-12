// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
module checker_test;
  reg [255:0] beat, expected_hash, actual_hash;
  reg [6:0] beat_index;
  reg [15:0] kind_id;
  reg [31:0] payload_len, received;
  reg [127:0] object_id, dataset_id;
  reg [63:0] version_id, ordinal_id;
  reg seen_header, seen_padding, hash_done;
  wire header_error, padding_error;
  wire [2:0] verdict;
  tidefs_frame_check dut(.*);

  reg clk = 0;
  reg [259:0] command;
  wire [258:0] offer;
  tidefs_frame_hash engine(.clk(clk), .command(command), .offer(offer));
  reg [255:0] frame_words[0:127];
  integer cases = 0, beats = 0, hashes = 0;
  task tick(input [3:0] control, input [255:0] word_in);
    begin command = {control,word_in}; #1; clk = 1; #1; clk = 0; #1; end
  endtask
  task hash_frame(input [255:0] rust_digest);
    integer i, elapsed;
    begin
      if (offer !== {3'b100,256'd0}) $fatal(1,"hash engine not idle");
      tick(4,0);
      i=0;
      for (elapsed=0; elapsed<1000 && !offer[256]; elapsed=elapsed+1) begin
        if (offer[257] && elapsed%4!=0) begin
          if (i==128) $fatal(1,"accepted more than a frame");
          tick(2,frame_words[i]); i=i+1;
        end else if (offer[257]) tick(0,~256'd0);
        else tick(6,256'd42); // stray start and data are ignored while mixing
      end
      if (offer !== {3'b001,rust_digest} || i!=128)
        $fatal(1,"case %0d: clocked hash offer %h, expected digest %h after 128 beats (got %0d)",cases,offer,rust_digest,i);
      tick(6,~256'd0);
      if (offer !== {3'b001,rust_digest}) $fatal(1,"hash result changed under backpressure");
      actual_hash=offer[255:0]; tick(1,0); hashes=hashes+1;
    end
  endtask
  task sample(input [6:0] idx, input [255:0] word_in, input h, p);
    begin
      frame_words[idx] = word_in; beat_index = idx; beat = word_in; #1;
      if ({header_error,padding_error} !== {h,p})
        $fatal(1,"case %0d beat %0d: flags %b%b expected %b%b",cases,idx,header_error,padding_error,h,p);
      // Both sticky inputs come from the DUT, not from the expected flags.
      {seen_header,seen_padding} = {header_error,padding_error};
      beats = beats + 1;
    end
  endtask
  task finish_case(input [2:0] code);
    begin
      #1;
      if (verdict !== code) $fatal(1,"case %0d: verdict %d expected %d",cases,verdict,code);
      cases = cases + 1;
    end
  endtask
  initial begin
    tick(8,0); // establish IDLE; no assumption on unreset datapath registers
`include "cases.svh"
    $display("PASSED %0d frame-check cases, %0d sampled beats", cases, beats);
    $display("PASSED %0d complete frame hashes through clocked RTL", hashes);
    $finish;
  end
endmodule
