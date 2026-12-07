// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// One outstanding 32-byte read for the active Join. A request transfers on valid/ready;
// its response must arrive on a later edge and echo the full tag and address.
// A stale response is consumed without forwarding any bytes to the verifier.
module tidefs_stage_reader(input wire clk, accepted, beat_ready, held,
  input wire [1023:0] proposed, input wire [1725:0] sideband,
  input wire read_ready, response_valid, input wire [127:0] response_tag,
  input wire [63:0] response_address, input wire [5:0] response_bytes,
  input wire [255:0] response_data, output wire [192:0] read_offer,
  output wire [1725:0] stream, output wire reads_drained);
  reg active, waiting;
  reg [51:0] page;
  reg [6:0] index;
  reg [127:0] tag;
  wire [63:0] address={page,index,5'd0};
  wire cancel=sideband[259] || (sideband[1725] && tag==sideband[1082:955]);
  wire service=active && beat_ready && !cancel;
  // Credit ownership outlives forwarding on abort. The table sees the same
  // request/ready handshake and the full 192-bit token on both ports.
  wire request;
  wire [191:0] returned={response_tag,response_address};
  tidefs_read_credits credits(.clk(clk), .reset(sideband[259]), .want(service && !waiting),
    .read_ready(read_ready), .response_valid(response_valid), .issued_token({tag,address}),
    .returned(returned), .request(request), .reads_drained(reads_drained));
  wire issue=request && read_ready;
  assign read_offer=request ? {1'b1,tag,address} : 193'd0;
  // Retirement cancels only forwarding; the return-credit table keeps the
  // issued transaction, including when abort and the reply share an edge.
  wire forward=service && waiting && response_valid && returned=={tag,address};
  // Only this reader can set the data, valid, LAST and byte count pins.
  assign stream={sideband[1725:267],forward ? response_bytes : 6'd0,
                 forward && index==127,sideband[259:258],forward,sideband[256],
                 forward ? response_data : 256'd0};
  always @(posedge clk) begin
    if (sideband[259]) begin active<=0; waiting<=0; end
    else if (accepted) begin active<=1; waiting<=0; index<=0;
      page<=proposed[255:204]; tag<=proposed[191:64]; end
    else if (cancel || held) begin active<=0; waiting<=0; end
    else if (forward) begin
      waiting<=0;
      if (response_bytes!=32 || index==127) active<=0;
      else index<=index+1'b1;
    end else if (issue) waiting<=1;
  end
endmodule
