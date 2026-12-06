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

  integer cases = 0, beats = 0;
  task sample(input [6:0] idx, input [255:0] word_in, input h, p);
    begin
      beat_index = idx; beat = word_in; #1;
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
    $finish;
  end
endmodule
