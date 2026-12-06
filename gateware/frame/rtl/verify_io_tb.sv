// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One line from the live file adapter drives one rising edge. Command lines
// carry record, registration and sideband. Return actual pre-/post-edge offers,
// sampled VerifyIO pins and dispatch disposition. EOF closes the simulator.
module verify_io_test;
  reg clk=0;
  reg [1725:0] sideband;
  reg command_valid, registration_valid;
  reg [1023:0] proposed, registered;
  reg [127:0] dataset;
  reg [31:0] payload_len;
  wire [1725:0] sample;
  wire accepted, rejected;
  wire [454:0] offer;
  reg [454:0] before_edge;
  tidefs_join_slot dut(.*);
  reg [8*1000-1:0] line;
  reg [1725:0] sampled;
  reg [1:0] disposition;
  integer rc;
  initial begin
    command_valid=0; registration_valid=0; sideband=1726'd1 << 259; #1; clk=1; #1; clk=0;
    forever begin
      rc=$fgets(line,32'h80000000);
      if (rc==0) begin $finish; end
      else if (rc==433) begin
        command_valid=0; registration_valid=0;
        if ($sscanf(line,"%h",sideband)!=1) $fatal(1,"malformed sideband");
      end else begin
        command_valid=1;
        if ($sscanf(line,"C %h %h %h %h %h %h",registration_valid,proposed,registered,dataset,payload_len,sideband)!=6)
          $fatal(1,"malformed command transaction");
      end
      #1; before_edge=offer; sampled=sample; disposition={rejected,accepted}; clk=1; #1; clk=0;
      $display("%0114h %0114h %0432h %h",before_edge,offer,sampled,disposition); $fflush();
    end
  end
endmodule
