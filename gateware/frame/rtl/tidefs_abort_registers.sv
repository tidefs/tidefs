// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One full low/high pair, then a single trigger. A write acknowledgement
// reports only acceptance of the register transaction, not retirement.
module tidefs_abort_registers(input wire clk, clear, write_enabled,
  input wire [11:0] address, input wire [3:0] strobe, input wire [31:0] data,
  output wire write_ok, trigger, output wire [63:0] operation);
  localparam EMPTY=2'd0, LOW=2'd1, ARMED=2'd2;
  reg [1:0] phase;
  reg [31:0] lo, hi;
  wire low_write=write_enabled && address==12'h100;
  wire high_write=write_enabled && address==12'h104;
  wire trigger_write=write_enabled && address==12'h108;
  wire whole=strobe==4'b1111;
  wire latch_high=whole && phase==LOW && {data,lo}!=64'd0;
  assign operation={hi,lo};
  assign trigger=!clear && trigger_write && whole && data==32'd1 && phase==ARMED;
  assign write_ok=!clear && ((low_write && whole) || (high_write && latch_high) || trigger);
  always @(posedge clk) begin
    if (clear || trigger_write) phase<=EMPTY;
    else if (low_write) begin lo<=data; phase<=whole ? LOW : EMPTY; end
    else if (high_write) begin hi<=data; phase<=latch_high ? ARMED : EMPTY; end
  end
endmodule
