// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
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

  // Testbench scheduling only. The round, diagonal wiring and permutation
  // come from the DUT; the testbench sequences repeats and the fixed tree.
  reg [511:0] state_in, message_in;
  wire [511:0] state_out, next_message;
  tidefs_hash_round round_dut(.*);
  localparam [255:0] IV = 256'h5be0cd191f83d9ab9b05688c510e527fa54ff53a3c6ef372bb67ae856a09e667;
  reg [255:0] frame_words[0:127];
  integer cases = 0, beats = 0, hashes = 0;
  task compress(input [255:0] cv, input [511:0] block_in,
                input [31:0] chunk, flags, output [255:0] result);
    integer r;
    begin
      state_in = {flags, 32'd64, 32'd0, chunk, IV[127:0], cv};
      message_in = block_in;
      for (r = 0; r < 7; r = r+1) begin
        #1;
        if (r != 6) {state_in, message_in} = {state_out, next_message};
      end
      result = state_out[511:256] ^ state_out[255:0];
    end
  endtask
  task hash_frame(input [255:0] rust_digest);
    reg [255:0] cv, leaves[0:3], left, right;
    integer c, b, i;
    begin
      for (c=0; c<4; c=c+1) begin
        cv = IV;
        for (b=0; b<16; b=b+1) begin
          i = 32*c+2*b;
          compress(cv, {frame_words[i+1],frame_words[i]}, c,
                   (b==0 ? 1 : 0) | (b==15 ? 2 : 0), cv);
        end
        leaves[c] = cv;
      end
      compress(IV, {leaves[1],leaves[0]}, 0, 4, left);
      compress(IV, {leaves[3],leaves[2]}, 0, 4, right);
      compress(IV, {right,left}, 0, 12, actual_hash);
      if (actual_hash !== rust_digest)
        $fatal(1,"case %0d: round RTL digest %h expected %h",cases,actual_hash,rust_digest);
      hashes = hashes + 1;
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
`include "cases.svh"
    $display("PASSED %0d frame-check cases, %0d sampled beats", cases, beats);
    $display("PASSED %0d complete frame hashes through round RTL", hashes);
    $finish;
  end
endmodule
