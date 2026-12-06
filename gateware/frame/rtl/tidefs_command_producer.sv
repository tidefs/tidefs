// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Command bank 0x40, producer words at +0x10/+0x14. Synchronous, privileged
// write port, not a PCIe endpoint. A low write alone never publishes work.
module tidefs_command_producer(input wire clk, clear, open_session, addressed,
  input wire producer_write, input wire [11:0] producer_address,
  input wire [31:0] producer_data, input wire [3:0] producer_strobe,
  input wire [63:0] command_consumer, output reg [63:0] published_position,
  output wire producer_write_ok);
  reg [31:0] shadow;
  reg have_low;
  wire access_ok=!clear && open_session && addressed && producer_write;
  wire low_write=access_ok && producer_address==12'h050;
  wire high_write=access_ok && producer_address==12'h054;
  wire whole=producer_strobe==4'b1111;
  wire [63:0] candidate={producer_data,shadow};
  wire commit=high_write && whole && have_low && candidate>=published_position &&
              candidate>=command_consumer && (candidate-command_consumer)<=64'd64;
  assign producer_write_ok=(low_write && whole) || commit;
  always @(posedge clk) begin
    if (clear) begin published_position<=0; have_low<=0; end
    else if (!open_session) have_low<=0;
    else if (low_write) begin shadow<=producer_data; have_low<=whole; end
    else if (high_write) begin
      have_low<=0; // rejected commits also require a new complete pair
      if (commit) published_position<=candidate;
    end
  end
endmodule
