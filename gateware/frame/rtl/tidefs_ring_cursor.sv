// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Host-owned ring cursor, two full words at LOW and LOW+4. Synchronous, privileged
// write port, not a PCIe endpoint. A low write alone never publishes work.
module tidefs_ring_cursor #(parameter [11:0] LOW=12'h050, parameter IS_CONSUMER=0)(input wire clk, clear, open_session, addressed,
  input wire producer_write, input wire [11:0] producer_address,
  input wire [31:0] producer_data, input wire [3:0] producer_strobe,
  input wire [63:0] device_position, output reg [63:0] published_position,
  output wire producer_write_ok);
  reg [31:0] shadow;
  reg have_low;
  wire access_ok=!clear && open_session && addressed && producer_write;
  wire low_write=access_ok && producer_address==LOW;
  wire high_write=access_ok && producer_address==(LOW+12'd4);
  wire whole=producer_strobe==4'b1111;
  wire [63:0] candidate={producer_data,shadow};
  wire in_window=IS_CONSUMER ? candidate<=device_position :
                 candidate>=device_position && (candidate-device_position)<=64'd64;
  wire commit=high_write && whole && have_low && candidate>=published_position && in_window;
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
