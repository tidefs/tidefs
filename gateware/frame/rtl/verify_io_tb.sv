// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One hex input from the live file adapter = one rising edge. Return the
// actual pre- and post-edge offers. EOF closes the simulator; no oracle here.
module verify_io_test;
  reg clk=0;
  reg [1725:0] sample;
  wire [454:0] offer;
  reg [454:0] before_edge;
  tidefs_frame_verify dut(.*);
  reg [8*434-1:0] line;
  integer rc;
  initial begin
    sample=1726'd1 << 259; #1; clk=1; #1; clk=0;
    forever begin
      rc=$fgets(line,32'h80000000);
      if (rc==0) begin $finish; end
      else if (rc!=433 || $sscanf(line,"%h",sample)!=1) $fatal(1,"malformed VerifyIO input");
      #1; before_edge=offer; clk=1; #1; clk=0;
      $display("%0114h %0114h",before_edge,offer); $fflush();
    end
  end
endmodule
