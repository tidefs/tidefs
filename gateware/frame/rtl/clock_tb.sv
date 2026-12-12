// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
module clock_test #(parameter integer EDGES=1);
  reg clk=0;
  reg [259:0] command;
  wire [258:0] offer;
  tidefs_frame_hash engine(.*);
  reg [518:0] samples[0:EDGES-1];
  integer i;
  initial begin
    $readmemh("edges.mem", samples);
    // Kôika starts idle; bring RTL there without initializing hidden state.
    command={4'b1000,256'd0}; #1; clk=1; #1; clk=0;
    for (i=0; i<EDGES; i=i+1) begin
      command=samples[i][518:259]; #1;
      if (offer !== samples[i][258:0])
        $fatal(1,"edge %0d: Exchange offered %h, expected %h", i, offer, samples[i][258:0]);
      clk=1; #1; clk=0;
    end
    #1; if (offer !== {3'b100,256'd0}) $fatal(1,"expected idle after final edge");
    $display("PASSED %0d clock edges and final idle", EDGES); $finish;
  end
endmodule
